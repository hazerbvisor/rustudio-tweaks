import AVFoundation
import CoreText
import Darwin
import Foundation
import GameController
import Metal
import ObjectiveC
import os
import UIKit
import UniformTypeIdentifiers

private let iosTextTraitNone: @convention(c) (UnsafeRawPointer, Selector) -> Int = { _, _ in
    UITextAutocapitalizationType.none.rawValue
}
private let iosTextTraitNo: @convention(c) (UnsafeRawPointer, Selector) -> Int = { _, _ in
    UITextAutocorrectionType.no.rawValue
}

private typealias OrigPressesImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer?
) -> Void

private typealias OrigCanPerformImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    Selector,
    UnsafeMutableRawPointer?
) -> Bool

private typealias OrigBoolNoArgImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector
) -> Bool

private typealias OrigOpenUrlImp = @convention(c) (
    UnsafeMutableRawPointer,
    Selector,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer,
    UnsafeMutableRawPointer
) -> Bool

private typealias ObjcExceptionCallback = @convention(c) (
    UnsafePointer<CChar>,
    UnsafePointer<CChar>,
    UnsafePointer<CChar>
) -> Void

private var gPreviousObjCExceptionHandler: (@convention(c) (NSException) -> Void)?
private var gObjcExceptionCb: ObjcExceptionCallback?

private let rustudioUncaughtObjCExceptionHandler: @convention(c) (NSException) -> Void = { exception in
    let name = exception.name.rawValue
    let reason = exception.reason ?? ""
    let stack = exception.callStackSymbols.joined(separator: "\n")
    RustudioIosBridge.shared.recordUncaughtException(name: name, reason: reason, stack: stack)
    gPreviousObjCExceptionHandler?(exception)
}

/// Real `UIApplicationDelegate` instantiated by `UIApplicationMain` (wired via
/// vendored `winit`). Handles cold- and warm-launch document opens from the iOS
/// Files app, AirDrop, Discord, and the Share Sheet.
@objc(RustudioAppDelegate)
public final class RustudioAppDelegate: NSObject, UIApplicationDelegate {
    public override init() {
        super.init()
    }

    public func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        if let url = launchOptions?[.url] as? URL {
            RustudioIosBridge.shared.noteLaunchURL(url)
        }
        return true
    }

    public func application(
        _ app: UIApplication,
        open url: URL,
        options: [UIApplication.OpenURLOptionsKey: Any] = [:]
    ) -> Bool {
        RustudioIosBridge.shared.clearLaunchURL()
        return RustudioIosBridge.shared.handleIncomingOpenURL(url)
    }
}

private final class RustudioIosTextPosition: UITextPosition {
    let offset: Int

    init(offset: Int) {
        self.offset = offset
        super.init()
    }
}

private final class RustudioIosTextRange: UITextRange {
    let startPos: RustudioIosTextPosition
    let endPos: RustudioIosTextPosition

    init(start: Int, end: Int) {
        let lo = min(start, end)
        let hi = max(start, end)
        self.startPos = RustudioIosTextPosition(offset: lo)
        self.endPos = RustudioIosTextPosition(offset: hi)
        super.init()
    }

    override var start: UITextPosition { startPos }
    override var end: UITextPosition { endPos }
    override var isEmpty: Bool { startPos.offset == endPos.offset }
}

/// Invisible full-bounds `UITextInput` responder that owns the iOS/iPadOS
/// software keyboard session so Rustudio gets:
/// - Native iPadOS shortcut bar (`inputAssistantItem`) / iPhone toolbar
///   (`inputAccessoryView`) with Undo, Redo, Select All, Cut, Copy, Paste, Done
/// - Spacebar trackpad floating cursor (`begin/update/endFloatingCursor`)
/// - Marked-text / IME composition support and reliable Return key delivery
private final class RustudioIosTextInputView: UIView, UITextInput {
    weak var bridge: RustudioIosBridge?
    weak var inputDelegate: UITextInputDelegate?
    var markedTextStyle: [NSAttributedString.Key: Any]?

    private var markedText: String = ""
    private var floatingLastPoint: CGPoint?
    private var floatingAccumX: CGFloat = 0
    private var floatingAccumY: CGFloat = 0
    private let floatingHaptic = UISelectionFeedbackGenerator()
    private var accessoryToolbar: UIToolbar?
    private var ipadLeadingGroups: [UIBarButtonItemGroup] = []
    private var ipadTrailingGroups: [UIBarButtonItemGroup] = []
    private var hideNativeAccessory: Bool = false
    private var inputTokenizerStorage: UITextInputStringTokenizer!

    // UITextInputTraits — keep code/identifiers untouched by OS autocorrect.
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var autocorrectionType: UITextAutocorrectionType = .no
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardType: UIKeyboardType = .default
    var returnKeyType: UIReturnKeyType = .default

    var hasActiveMarkedText: Bool { !markedText.isEmpty }

    init(bridge: RustudioIosBridge) {
        self.bridge = bridge
        super.init(frame: .zero)
        self.isUserInteractionEnabled = false
        self.backgroundColor = .clear
        self.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        self.inputTokenizerStorage = UITextInputStringTokenizer(textInput: self)
        configureInputBar()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var canBecomeFirstResponder: Bool { true }

    override var inputAccessoryView: UIView? {
        if UIDevice.current.userInterfaceIdiom == .pad || hideNativeAccessory {
            return nil
        }
        return accessoryToolbar
    }

    func setNativeAccessoryHidden(_ hidden: Bool) {
        guard hideNativeAccessory != hidden else { return }
        hideNativeAccessory = hidden
        if hidden {
            inputAssistantItem.leadingBarButtonGroups = []
            inputAssistantItem.trailingBarButtonGroups = []
        } else if UIDevice.current.userInterfaceIdiom == .pad {
            inputAssistantItem.leadingBarButtonGroups = ipadLeadingGroups
            inputAssistantItem.trailingBarButtonGroups = ipadTrailingGroups
        }
        if isFirstResponder {
            reloadInputViews()
        }
    }

    override func resignFirstResponder() -> Bool {
        markedText = ""
        endFloatingCursor()
        return super.resignFirstResponder()
    }

    private func makeBarItem(
        title: String,
        systemImage: String,
        action: Selector
    ) -> UIBarButtonItem {
        let item: UIBarButtonItem
        if let image = UIImage(systemName: systemImage) {
            item = UIBarButtonItem(image: image, style: .plain, target: self, action: action)
            item.accessibilityLabel = title
        } else {
            item = UIBarButtonItem(title: title, style: .plain, target: self, action: action)
        }
        return item
    }

    private func configureInputBar() {
        let undo = makeBarItem(title: "Undo", systemImage: "arrow.uturn.backward", action: #selector(handleUndoAction))
        let redo = makeBarItem(title: "Redo", systemImage: "arrow.uturn.forward", action: #selector(handleRedoAction))
        let selectAllItem = makeBarItem(title: "Select All", systemImage: "selection.pin.in.out", action: #selector(handleSelectAllAction))
        let cutItem = makeBarItem(title: "Cut", systemImage: "scissors", action: #selector(handleCutAction))
        let copyItem = makeBarItem(title: "Copy", systemImage: "doc.on.doc", action: #selector(handleCopyAction))
        let pasteItem = makeBarItem(title: "Paste", systemImage: "doc.on.clipboard", action: #selector(handlePasteAction))
        let dismissItem = makeBarItem(title: "Hide Keyboard", systemImage: "keyboard.chevron.compact.down", action: #selector(handleDismissKeyboardAction))

        if UIDevice.current.userInterfaceIdiom == .pad {
            ipadLeadingGroups = [
                UIBarButtonItemGroup(barButtonItems: [undo, redo], representativeItem: nil),
            ]
            ipadTrailingGroups = [
                UIBarButtonItemGroup(
                    barButtonItems: [selectAllItem, cutItem, copyItem, pasteItem, dismissItem],
                    representativeItem: nil
                ),
            ]
            inputAssistantItem.leadingBarButtonGroups = hideNativeAccessory ? [] : ipadLeadingGroups
            inputAssistantItem.trailingBarButtonGroups = hideNativeAccessory ? [] : ipadTrailingGroups
            accessoryToolbar = nil
        } else {
            let toolbar = UIToolbar(frame: CGRect(x: 0, y: 0, width: UIScreen.main.bounds.width, height: 44))
            toolbar.barStyle = .default
            toolbar.isTranslucent = true
            let flex = { UIBarButtonItem(barButtonSystemItem: .flexibleSpace, target: nil, action: nil) }
            toolbar.items = [
                undo,
                flex(),
                redo,
                flex(),
                selectAllItem,
                flex(),
                cutItem,
                flex(),
                copyItem,
                flex(),
                pasteItem,
                flex(),
                dismissItem,
            ]
            toolbar.sizeToFit()
            accessoryToolbar = toolbar
        }
    }

    @objc private func handleUndoAction() {
        bridge?.enqueueSimpleAction("A:undo")
    }

    @objc private func handleRedoAction() {
        bridge?.enqueueSimpleAction("A:redo")
    }

    @objc private func handleSelectAllAction() {
        bridge?.enqueueSimpleAction("A:select_all")
    }

    @objc private func handleCutAction() {
        bridge?.enqueueSimpleAction("A:cut")
    }

    @objc private func handleCopyAction() {
        bridge?.enqueueSimpleAction("A:copy")
    }

    @objc private func handlePasteAction() {
        bridge?.enqueuePaste(shift: false)
    }

    @objc private func handleDismissKeyboardAction() {
        bridge?.dismissKeyboardFromBar()
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if bridge?.canPerformEditAction(action) == true {
            return true
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func copy(_ sender: Any?) {
        bridge?.enqueueSimpleAction("A:copy")
    }

    override func cut(_ sender: Any?) {
        bridge?.enqueueSimpleAction("A:cut")
    }

    override func paste(_ sender: Any?) {
        bridge?.enqueuePaste(shift: false)
    }

    override func selectAll(_ sender: Any?) {
        bridge?.enqueueSimpleAction("A:select_all")
    }

    // Virtual document: " " + markedText + " "
    // Having a non-empty sentinel character on both sides of the caret ensures
    // UIKit always enables Backspace and Spacebar trackpad cursor dragging.
    private var virtualDocument: String {
        " " + markedText + " "
    }

    private var docUtf16Length: Int {
        2 + markedText.utf16.count
    }

    private var defaultCaretOffset: Int {
        1 + markedText.utf16.count
    }

    private func clampOffset(_ offset: Int) -> Int {
        max(0, min(docUtf16Length, offset))
    }

    private func flushMarkedTextToBackspace() {
        let count = markedText.unicodeScalars.count
        markedText = ""
        if count > 0 {
            bridge?.enqueueBackspace(count: count)
        }
    }

    // MARK: - UIKeyInput

    var hasText: Bool { true }

    func insertText(_ text: String) {
        flushMarkedTextToBackspace()
        guard !text.isEmpty else { return }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
            .replacingOccurrences(of: "\u{3}", with: "\n")
        let parts = normalized.split(separator: "\n", omittingEmptySubsequences: false)
        for (idx, part) in parts.enumerated() {
            if !part.isEmpty {
                bridge?.enqueueTextInput(String(part))
            }
            if idx + 1 < parts.count {
                bridge?.enqueueKeyTap(usage: 0x28, mods: 0)
            }
        }
    }

    func deleteBackward() {
        if !markedText.isEmpty {
            let removed = markedText.removeLast()
            let count = max(1, removed.unicodeScalars.count)
            bridge?.enqueueBackspace(count: count)
        } else {
            bridge?.enqueueBackspace(count: 1)
        }
    }

    // MARK: - UITextInput

    var beginningOfDocument: UITextPosition {
        RustudioIosTextPosition(offset: 0)
    }

    var endOfDocument: UITextPosition {
        RustudioIosTextPosition(offset: docUtf16Length)
    }

    var selectedTextRange: UITextRange? {
        get {
            let pos = defaultCaretOffset
            return RustudioIosTextRange(start: pos, end: pos)
        }
        set {
            // Selection state lives in egui/Rust.
        }
    }

    var markedTextRange: UITextRange? {
        guard !markedText.isEmpty else { return nil }
        return RustudioIosTextRange(start: 1, end: 1 + markedText.utf16.count)
    }

    var tokenizer: UITextInputTokenizer {
        inputTokenizerStorage
    }

    func text(in range: UITextRange) -> String? {
        guard let r = range as? RustudioIosTextRange else { return nil }
        let doc = virtualDocument
        let utf16 = doc.utf16
        let start = clampOffset(r.startPos.offset)
        let end = clampOffset(r.endPos.offset)
        guard start <= end,
              let sIdx = utf16.index(utf16.startIndex, offsetBy: start, limitedBy: utf16.endIndex),
              let eIdx = utf16.index(utf16.startIndex, offsetBy: end, limitedBy: utf16.endIndex)
        else { return "" }
        return String(utf16[sIdx..<eIdx])
    }

    func replace(_ range: UITextRange, withText text: String) {
        insertText(text)
    }

    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {
        let next = markedText ?? ""
        flushMarkedTextToBackspace()
        self.markedText = next
        if !next.isEmpty {
            bridge?.enqueueTextInput(next)
        }
    }

    func unmarkText() {
        markedText = ""
    }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        guard let a = fromPosition as? RustudioIosTextPosition,
              let b = toPosition as? RustudioIosTextPosition
        else { return nil }
        return RustudioIosTextRange(start: clampOffset(a.offset), end: clampOffset(b.offset))
    }

    func position(from position: UITextPosition, offset: Int) -> UITextPosition? {
        guard let p = position as? RustudioIosTextPosition else { return nil }
        let target = p.offset + offset
        guard target >= 0 && target <= docUtf16Length else { return nil }
        return RustudioIosTextPosition(offset: target)
    }

    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset: Int) -> UITextPosition? {
        let delta: Int
        switch direction {
        case .left, .up:
            delta = -offset
        case .right, .down:
            delta = offset
        @unknown default:
            delta = offset
        }
        return self.position(from: position, offset: delta)
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        guard let a = position as? RustudioIosTextPosition,
              let b = other as? RustudioIosTextPosition
        else { return .orderedSame }
        if a.offset < b.offset { return .orderedAscending }
        if a.offset > b.offset { return .orderedDescending }
        return .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int {
        guard let a = from as? RustudioIosTextPosition,
              let b = toPosition as? RustudioIosTextPosition
        else { return 0 }
        return b.offset - a.offset
    }

    func position(within range: UITextRange, farthestIn direction: UITextLayoutDirection) -> UITextPosition? {
        guard let r = range as? RustudioIosTextRange else { return nil }
        switch direction {
        case .left, .up:
            return r.startPos
        case .right, .down:
            return r.endPos
        @unknown default:
            return r.endPos
        }
    }

    func characterRange(byExtending position: UITextPosition, in direction: UITextLayoutDirection) -> UITextRange? {
        guard let p = position as? RustudioIosTextPosition else { return nil }
        switch direction {
        case .left, .up:
            return RustudioIosTextRange(start: 0, end: clampOffset(p.offset))
        case .right, .down:
            return RustudioIosTextRange(start: clampOffset(p.offset), end: docUtf16Length)
        @unknown default:
            return RustudioIosTextRange(start: clampOffset(p.offset), end: docUtf16Length)
        }
    }

    func baseWritingDirection(for position: UITextPosition, in direction: UITextStorageDirection) -> NSWritingDirection {
        .leftToRight
    }

    func setBaseWritingDirection(_ writingDirection: NSWritingDirection, for range: UITextRange) {}

    func firstRect(for range: UITextRange) -> CGRect {
        CGRect(x: bounds.midX, y: bounds.midY, width: 2, height: 20)
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        CGRect(x: bounds.midX, y: bounds.midY, width: 2, height: 20)
    }

    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        []
    }

    func closestPosition(to point: CGPoint) -> UITextPosition? {
        RustudioIosTextPosition(offset: defaultCaretOffset)
    }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? {
        range.end
    }

    func characterRange(at point: CGPoint) -> UITextRange? {
        selectedTextRange
    }

    // MARK: - Spacebar Trackpad Floating Cursor

    func beginFloatingCursor(at point: CGPoint) {
        guard point.x.isFinite && point.y.isFinite else { return }
        floatingLastPoint = point
        floatingAccumX = 0
        floatingAccumY = 0
        floatingHaptic.prepare()
    }

    func updateFloatingCursor(at point: CGPoint) {
        guard point.x.isFinite && point.y.isFinite else { return }
        guard let last = floatingLastPoint else {
            floatingLastPoint = point
            return
        }
        floatingLastPoint = point
        floatingAccumX += point.x - last.x
        floatingAccumY += point.y - last.y

        let stepX: CGFloat = 11.0
        let stepY: CGFloat = 20.0
        var moved = false

        var hSteps = 0
        while floatingAccumX >= stepX && hSteps < 8 {
            floatingAccumX -= stepX
            bridge?.enqueueKeyTap(usage: 0x4F, mods: 0) // ArrowRight
            moved = true
            hSteps += 1
        }
        while floatingAccumX <= -stepX && hSteps < 8 {
            floatingAccumX += stepX
            bridge?.enqueueKeyTap(usage: 0x50, mods: 0) // ArrowLeft
            moved = true
            hSteps += 1
        }

        var vSteps = 0
        while floatingAccumY >= stepY && vSteps < 8 {
            floatingAccumY -= stepY
            bridge?.enqueueKeyTap(usage: 0x51, mods: 0) // ArrowDown
            moved = true
            vSteps += 1
        }
        while floatingAccumY <= -stepY && vSteps < 8 {
            floatingAccumY += stepY
            bridge?.enqueueKeyTap(usage: 0x52, mods: 0) // ArrowUp
            moved = true
            vSteps += 1
        }

        if moved {
            floatingHaptic.selectionChanged()
        }
    }

    func endFloatingCursor() {
        floatingLastPoint = nil
        floatingAccumX = 0
        floatingAccumY = 0
    }
}

// UIKit publishes absolute pointer positions and the system's accelerated wheel
// gestures. GameController publishes *relative* motion with +Y up. Only consume
// the latter while the scene has actually granted our pointer lock; consuming
// both paths together would double every movement and click.
private final class NativeMouse: NSObject {
    static let shared = NativeMouse()

    // Matches virtual_mouse::on_ios_mouse. All UI access and callbacks are on
    // the main queue. Positions and fallback look deltas are framebuffer pixels.
    typealias Sink = @convention(c) (Int32, Int32, Float, Float, Float, Float) -> Void
    private enum Packet: Int32 { case absolute = 0, relative, wheel, leave, handoff }
    private var sink: Sink?
    private weak var host: UIView?
    private var hooksInstalled = false
    private var buttons: Int32 = 0
    private var lastPoint: CGPoint?
    private var active = false
    private var wantsLock = false

    func start(_ callback: @escaping Sink) {
        sink = callback
        if let window = RustudioIosBridge.shared.activeWindow() {
            attach(to: window)
        }
    }

    private var acceptsInput: Bool {
        guard let window = host?.window, window.isKeyWindow,
              UIApplication.shared.applicationState == .active else { return false }
        return RustudioIosBridge.shared.shouldInterceptWindow(window)
    }

    private var locked: Bool {
        host?.window?.windowScene?.pointerLockState?.isLocked == true
    }

    func setLock(_ requested: Bool) {
        // The soft trackpad can request a look grab too. Never hide the system
        // pointer on its behalf, or when relative inputs are unavailable.
        let enable = requested && active && acceptsInput && GCMouse.mice().contains { $0.mouseInput != nil }
        guard wantsLock != enable else { return }
        wantsLock = enable
        host?.window?.rootViewController?.setNeedsUpdateOfPrefersPointerLocked()
    }

    private func emit(_ kind: Packet, _ x: Float = -1, _ y: Float = -1,
                      _ dx: Float = 0, _ dy: Float = 0) {
        sink?(kind.rawValue, buttons, x, y, dx, dy)
        RustudioIosBridge.shared.notifyInputWake()
    }

    private func reset(handoff: Bool = false) {
        setLock(false)
        guard active else { return }
        active = false
        buttons = 0
        lastPoint = nil
        // A direct touch has its own position. Don't erase it with PointerGone.
        emit(handoff ? .handoff : .leave)
    }

    func attach(to window: UIWindow) {
        guard sink != nil, let controller = window.rootViewController,
              let view = controller.view, view !== host,
              NSStringFromClass(type(of: view)) == "WinitUIView",
              NSStringFromClass(type(of: controller)) == "WinitUIViewController" else { return }
        reset()
        host = view
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(hovered(_:)))
        hover.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        hover.cancelsTouchesInView = false
        view.addGestureRecognizer(hover)
        let scroll = UIPanGestureRecognizer(target: self, action: #selector(scrolled(_:)))
        scroll.allowedTouchTypes = [] // wheel / two-finger scrolling only, never steal finger pans
        scroll.allowedScrollTypesMask = .all
        scroll.cancelsTouchesInView = false
        view.addGestureRecognizer(scroll)

        guard !hooksInstalled else { return }
        hooksInstalled = true
        let viewClass: AnyClass = type(of: view)
        installTouchHook(viewClass, #selector(UIResponder.touchesBegan(_:with:)), .began)
        installTouchHook(viewClass, #selector(UIResponder.touchesMoved(_:with:)), .moved)
        installTouchHook(viewClass, #selector(UIResponder.touchesEnded(_:with:)), .ended)
        installTouchHook(viewClass, #selector(UIResponder.touchesCancelled(_:with:)), .cancelled)
        let preference: @convention(block) (UIViewController) -> Bool = { controller in
            let mouse = NativeMouse.shared
            return controller === mouse.host?.window?.rootViewController && mouse.wantsLock
        }
        class_replaceMethod(type(of: controller), #selector(getter: UIViewController.prefersPointerLocked),
                            imp_implementationWithBlock(preference), "B@:")

        let nc = NotificationCenter.default
        for name in [UIApplication.willResignActiveNotification, .GCMouseDidDisconnect] {
            nc.addObserver(forName: name, object: nil, queue: .main) { _ in
                NativeMouse.shared.reset()
            }
        }
        nc.addObserver(forName: UIWindow.didResignKeyNotification, object: nil, queue: .main) { note in
            if let window = note.object as? UIWindow, window === NativeMouse.shared.host?.window {
                NativeMouse.shared.reset()
            }
        }
        nc.addObserver(forName: UIPointerLockState.didChangeNotification, object: nil, queue: .main) { note in
            let mouse = NativeMouse.shared
            guard let state = note.object as? UIPointerLockState,
                  state === mouse.host?.window?.windowScene?.pointerLockState else { return }
            mouse.lastPoint = nil // no jump from the last pre-lock hover
            if !state.isLocked && mouse.buttons != 0 { mouse.reset() }
        }
        nc.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { note in
            if let mouse = note.object as? GCMouse { NativeMouse.shared.bind(mouse) }
        }
        GCMouse.mice().forEach { bind($0) }
    }

    private func bind(_ mouse: GCMouse) {
        guard let profile = mouse.mouseInput else { return }
        mouse.handlerQueue = .main
        profile.mouseMovedHandler = { [weak self] _, dx, dy in
            guard let self, self.locked, self.acceptsInput else { return }
            self.emit(.relative, -1, -1, dx, -dy)
        }
        let controls: [(GCControllerButtonInput?, Int32)] = [
            (profile.leftButton, 1), (profile.rightButton, 2), (profile.middleButton, 4)
        ]
        for (button, bit) in controls {
            button?.pressedChangedHandler = { [weak self] _, _, down in
                guard let self, self.locked, self.acceptsInput else { return }
                let mask = down ? (self.buttons | bit) : (self.buttons & ~bit)
                guard mask != self.buttons else { return }
                self.buttons = mask
                self.emit(.relative)
            }
        }
        profile.scroll.valueChangedHandler = { [weak self] _, dx, dy in
            guard let self, self.locked, self.acceptsInput else { return }
            self.emit(.wheel, -1, -1, dx, dy)
        }
    }

    // winit 0.30's iOS backend treats every UITouch as a finger. Filter only
    // indirect pointers on Rustudio's own view, forwarding the unmodified set
    // for ordinary touches and preserving Pencil/direct members of mixed sets.
    private func installTouchHook(_ cls: AnyClass, _ selector: Selector, _ phase: UITouch.Phase) {
        guard let original = class_getMethodImplementation(cls, selector) else { return }
        let function = unsafeBitCast(original, to: OrigPressesImp.self)
        let block: @convention(block) (UIView, NSSet, UIEvent?) -> Void = { view, touches, event in
            let mouse = NativeMouse.shared
            var pass = touches
            if view === mouse.host {
                let all = touches.compactMap { $0 as? UITouch }
                let real = all.filter { $0.type != .indirectPointer }
                if let pointer = all.first(where: { $0.type == .indirectPointer }) {
                    mouse.click(pointer, phase: phase, event: event, view: view)
                    if real.isEmpty { return }
                    pass = NSSet(array: real)
                }
                if phase == .began && mouse.buttons == 0 && !mouse.locked {
                    mouse.reset(handoff: true)
                }
            }
            function(Unmanaged.passUnretained(view).toOpaque(), selector,
                     Unmanaged.passUnretained(pass).toOpaque(),
                     event.map { Unmanaged.passUnretained($0).toOpaque() })
        }
        class_replaceMethod(cls, selector, imp_implementationWithBlock(block), "v@:@@")
    }

    private func click(_ touch: UITouch, phase: UITouch.Phase, event: UIEvent?, view: UIView) {
        guard acceptsInput else { reset(); return }
        guard !locked else { return } // includes UIKit cancellation on capture
        if phase == .cancelled { reset(); return }
        let mask = Int32((event?.buttonMask.rawValue ?? 0) & 7)
        switch phase {
        case .began: buttons = mask == 0 ? 1 : mask
        case .moved: if mask != 0 { buttons = mask }
        case .ended: buttons = 0
        default: return
        }
        absolute(touch.location(in: view), in: view, moving: phase == .moved)
    }

    private func absolute(_ point: CGPoint, in view: UIView, moving: Bool) {
        let scale = view.contentScaleFactor
        let previous = lastPoint ?? point
        lastPoint = point
        active = true
        // When iPadOS declines lock (e.g. multitasking), feed bounded UIKit
        // deltas for camera look. Do not create raw deltas on a press, a jump
        // back from a modal window or ordinary hover over UI.
        let look = moving && (wantsLock || buttons & 2 != 0)
        emit(.absolute, Float(max(0, point.x) * scale), Float(max(0, point.y) * scale),
             look ? Float((point.x - previous.x) * scale) : 0,
             look ? Float((point.y - previous.y) * scale) : 0)
    }

    @objc private func hovered(_ gesture: UIHoverGestureRecognizer) {
        guard let view = host, gesture.view === view, !locked, acceptsInput else { return }
        switch gesture.state {
        case .began, .changed:
            absolute(gesture.location(in: view), in: view, moving: gesture.state == .changed)
        case .ended, .cancelled:
            if buttons == 0 && !wantsLock { reset() }
        default: break
        }
    }

    @objc private func scrolled(_ gesture: UIPanGestureRecognizer) {
        guard let view = host, gesture.view === view, !locked, acceptsInput else { return }
        let delta = gesture.translation(in: view)
        gesture.setTranslation(.zero, in: view)
        guard delta != .zero else { return }
        let point = gesture.location(in: view)
        active = true
        // Match the virtual touchpad's 22 UIKit points per wheel notch. UIKit
        // already applies natural scroll preferences, so don't flip the signs.
        emit(.wheel, Float(max(0, point.x) * view.contentScaleFactor),
             Float(max(0, point.y) * view.contentScaleFactor), Float(delta.x / 22), Float(delta.y / 22))
    }
}

/// Native UIKit/AVFoundation bridge called from Rust (`crates/rustudio-core/src/ios_ffi.rs`).
private final class RustudioIosBridge: NSObject {
    static let shared = RustudioIosBridge()

    private let lock = NSLock()
    private var cachedSafeInsets: (Float, Float, Float, Float) = (0, 0, 0, 0)
    private var cachedIsIpad: Bool?
    private var imeHeightDp: Float = 0.0
    private var imeWasVisible = false
    private var inputBlurred = false
    private var textTraitsInstalled = false
    private var windowInputHooksInstalled = false
    private var editActionHooksInstalled = false
    private var responderHooksInstalled = false
    private var openUrlHookInstalled = false
    private var exceptionHandlerInstalled = false
    private var isRedirectingFirstResponder = false
    private var nativeAccessoryHidden = false
    private var textInputView: RustudioIosTextInputView?
    private var hardwareKeyboardConnected = false
    private var sawHardwareKey = false
    private var modifierMask: UInt32 = 0
    private var heldModifierUsages = Set<Int>()
    private var heldKeyUsages = Set<Int>()
    private var pendingInputEvents: [String] = []
    private var inputWakeCb: (@convention(c) () -> Void)?
    private var lastMemoryWarning: Date?
    private var pendingOpenPaths: [String] = []
    private var pendingLaunchURL: URL?
    private var lastHandledOpenURLPath: String?
    private var lastHandledOpenURLAt: Date?
    private var activeScopedURLs: [URL] = []
    private var activePickerDelegate: DocumentPickerCoordinator?
    private var activeExportPickerDelegate: DocumentPickerCoordinator?
    private var pickSequence: UInt64 = 0
    private var backgroundTaskId: UIBackgroundTaskIdentifier = .invalid

    func install() {
        // Keep `RustudioAppDelegate` linked and registered with the ObjC runtime
        // before `winit` calls `UIApplicationMain`.
        _ = RustudioAppDelegate.self
        installUncaughtExceptionHandlerIfNeeded()
        if Thread.isMainThread {
            let pad = UIDevice.current.userInterfaceIdiom == .pad
            lock.lock()
            cachedIsIpad = pad
            lock.unlock()
            installAppDelegateOpenURLHookIfNeeded()
        } else {
            DispatchQueue.main.async {
                self.installAppDelegateOpenURLHookIfNeeded()
            }
        }
        let hwKb = GCKeyboard.coalesced != nil
        lock.lock()
        hardwareKeyboardConnected = hwKb
        lock.unlock()
        configureAudioSession()
        installObservers()
        ensureDocumentsDir()
        scanInbox()
    }

    private func installUncaughtExceptionHandlerIfNeeded() {
        lock.lock()
        guard !exceptionHandlerInstalled else {
            lock.unlock()
            return
        }
        exceptionHandlerInstalled = true
        lock.unlock()
        gPreviousObjCExceptionHandler = NSGetUncaughtExceptionHandler()
        NSSetUncaughtExceptionHandler(rustudioUncaughtObjCExceptionHandler)
    }

    func setObjcExceptionCallback(_ cb: ObjcExceptionCallback?) {
        gObjcExceptionCb = cb
    }

    func recordUncaughtException(name: String, reason: String, stack: String) {
        NSLog("[RustudioIosBridge] Uncaught NSException %@: %@\n%@", name, reason, stack)
        if let cb = gObjcExceptionCb {
            name.withCString { namePtr in
                reason.withCString { reasonPtr in
                    stack.withCString { stackPtr in
                        cb(namePtr, reasonPtr, stackPtr)
                    }
                }
            }
            return
        }
        writeFallbackExceptionCrashReport(name: name, reason: reason, stack: stack)
    }

    private func writeFallbackExceptionCrashReport(name: String, reason: String, stack: String) {
        let fm = FileManager.default
        guard let caches = fm.urls(for: .cachesDirectory, in: .userDomainMask).first else {
            return
        }
        let crashDir = caches
            .appendingPathComponent("rustudio", isDirectory: true)
            .appendingPathComponent("crash", isDirectory: true)
        try? fm.createDirectory(at: crashDir, withIntermediateDirectories: true)
        let df = DateFormatter()
        df.locale = Locale(identifier: "en_US_POSIX")
        df.dateFormat = "yyyyMMdd-HHmmss"
        let stamp = df.string(from: Date())
        let pid = ProcessInfo.processInfo.processIdentifier
        let path = crashDir.appendingPathComponent("\(stamp)-\(pid).txt")
        let summary = reason.isEmpty ? name : "\(name): \(reason)"
        let body = """
        rustudio crashed: fatal objc exception: \(summary)

        rustudio (ios pre-init) crashed: objc exception
        pid \(pid)

        NSException: \(name)
        reason: \(reason)

        callStackSymbols:
        \(stack)
        """
        try? body.write(to: path, atomically: true, encoding: .utf8)
    }

    func isIpad() -> Bool {
        lock.lock()
        if let cached = cachedIsIpad {
            lock.unlock()
            return cached
        }
        lock.unlock()
        if Thread.isMainThread {
            let pad = UIDevice.current.userInterfaceIdiom == .pad
            lock.lock()
            cachedIsIpad = pad
            lock.unlock()
            return pad
        }
        // Never call DispatchQueue.main.sync here: the main thread may be
        // blocked joining a worker thread (such as `ios-shader` during startup).
        var size = 0
        sysctlbyname("hw.machine", nil, &size, nil, 0)
        if size > 0 {
            var buf = [CChar](repeating: 0, count: size)
            if sysctlbyname("hw.machine", &buf, &size, nil, 0) == 0 {
                return String(cString: buf).hasPrefix("iPad")
            }
        }
        return false
    }

    private func ensureDocumentsDir() {
        let fm = FileManager.default
        if let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first {
            try? fm.createDirectory(at: docs, withIntermediateDirectories: true)
            // iOS Files hides an app's "On My iPhone/iPad > Rustudio" folder while
            // `Documents/` is empty. Pre-create user-facing subfolders so the
            // Rustudio folder appears in Files immediately on first launch.
            try? fm.createDirectory(
                at: docs.appendingPathComponent("Projects", isDirectory: true),
                withIntermediateDirectories: true
            )
            try? fm.createDirectory(
                at: docs.appendingPathComponent("Screenshots", isDirectory: true),
                withIntermediateDirectories: true
            )
        }
        pruneStaleExportDirs()
    }

    private func pruneStaleExportDirs() {
        let fm = FileManager.default
        let tmp = fm.temporaryDirectory
        guard let items = try? fm.contentsOfDirectory(
            at: tmp,
            includingPropertiesForKeys: [.contentModificationDateKey],
            options: []
        ) else { return }
        let cutoff = Date().addingTimeInterval(-3600.0)
        for item in items where item.lastPathComponent.hasPrefix("rustudio_export_") {
            let mtime = (try? item.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate)
                ?? .distantPast
            if mtime < cutoff {
                try? fm.removeItem(at: item)
            }
        }
    }

    private func configureAudioSession() {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        try? session.setActive(true)
    }

    private func installObservers() {
        let nc = NotificationCenter.default

        nc.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard
                let typeRaw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                let type = AVAudioSession.InterruptionType(rawValue: typeRaw),
                type == .ended
            else { return }
            self?.configureAudioSession()
        }

        nc.addObserver(
            forName: UIResponder.keyboardWillChangeFrameNotification,
            object: nil,
            queue: .main
        ) { [weak self] note in
            guard let self else { return }
            guard let rawEndFrame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else {
                return
            }
            let win = self.activeWindow()
            let endFrame = win?.convert(rawEndFrame, from: nil) ?? rawEndFrame
            let screenHeight = win?.bounds.height ?? UIScreen.main.bounds.height
            let visibleHeight = max(0.0, Float(screenHeight - endFrame.origin.y))
            self.lock.lock()
            let wasVisible = self.imeWasVisible
            self.imeHeightDp = visibleHeight
            self.imeWasVisible = visibleHeight > 40.0
            if self.imeWasVisible {
                self.inputBlurred = false
            } else if wasVisible {
                self.inputBlurred = true
            }
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIResponder.keyboardWillHideNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            if self.imeWasVisible {
                self.inputBlurred = true
            }
            self.imeHeightDp = 0.0
            self.imeWasVisible = false
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            self.lastMemoryWarning = Date()
            self.lock.unlock()
        }

        nc.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.configureTextInputTraitsIfNeeded()
            self?.installInputHooksIfNeeded()
            self?.flushPendingLaunchURLIfNeeded()
            self?.scanInbox()
        }

        nc.addObserver(
            forName: NSNotification.Name.GCKeyboardDidConnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.lock.lock()
            self.hardwareKeyboardConnected = true
            self.lock.unlock()
            self.notifyInputWake()
        }

        nc.addObserver(
            forName: NSNotification.Name.GCKeyboardDidDisconnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            let connected = GCKeyboard.coalesced != nil
            self.lock.lock()
            self.hardwareKeyboardConnected = connected
            if !connected {
                self.sawHardwareKey = false
            }
            self.lock.unlock()
            self.notifyInputWake()
        }

        nc.addObserver(
            forName: UIApplication.willResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.releaseAllHardwareKeys()
        }

        // Request an iOS background execution window (~25-30s) when tabbing out
        // so live Team Create QUIC keepalives and PingBack replies stay alive
        // across short app switches instead of freezing the socket immediately.
        nc.addObserver(
            forName: UIApplication.didEnterBackgroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.beginBackgroundKeepAliveTask()
        }

        nc.addObserver(
            forName: UIApplication.willEnterForegroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.endBackgroundKeepAliveTask()
        }

        nc.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.endBackgroundKeepAliveTask()
        }
    }

    private func beginBackgroundKeepAliveTask() {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in self?.beginBackgroundKeepAliveTask() }
            return
        }
        endBackgroundKeepAliveTask()
        let app = UIApplication.shared
        var taskId: UIBackgroundTaskIdentifier = .invalid
        taskId = app.beginBackgroundTask(withName: "RustudioNetworkKeepAlive") { [weak self] in
            if let self {
                self.lock.lock()
                let current = self.backgroundTaskId
                if current == taskId {
                    self.backgroundTaskId = .invalid
                }
                self.lock.unlock()
            }
            if taskId != .invalid {
                app.endBackgroundTask(taskId)
            }
        }
        lock.lock()
        backgroundTaskId = taskId
        lock.unlock()
    }

    private func endBackgroundKeepAliveTask() {
        lock.lock()
        let taskId = backgroundTaskId
        backgroundTaskId = .invalid
        lock.unlock()
        guard taskId != .invalid else { return }
        if Thread.isMainThread {
            UIApplication.shared.endBackgroundTask(taskId)
        } else {
            DispatchQueue.main.async {
                UIApplication.shared.endBackgroundTask(taskId)
            }
        }
    }

    /// Disables iOS autocorrect, auto-capitalization, spellcheck, smart quotes,
    /// smart dashes, and smart insert/delete on winit's `WinitView` so Luau
    /// scripts, identifiers, and chat inputs aren't mangled by the OS keyboard.
    func configureTextInputTraitsIfNeeded() {
        guard Thread.isMainThread else { return }
        installInputHooksIfNeeded()
        guard !textTraitsInstalled else { return }
        guard let root = activeWindow()?.rootViewController?.view else { return }
        textTraitsInstalled = true
        let cls: AnyClass = type(of: root)
        let noneImp = unsafeBitCast(iosTextTraitNone, to: IMP.self)
        let noImp = unsafeBitCast(iosTextTraitNo, to: IMP.self)
        class_replaceMethod(cls, Selector(("autocapitalizationType")), noneImp, "q@:")
        class_replaceMethod(cls, Selector(("autocorrectionType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("spellCheckingType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartQuotesType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartDashesType")), noImp, "q@:")
        class_replaceMethod(cls, Selector(("smartInsertDeleteType")), noImp, "q@:")
        if root.isFirstResponder {
            root.reloadInputViews()
        }
    }

    func setInputWakeCallback(_ cb: (@convention(c) () -> Void)?) {
        lock.lock()
        inputWakeCb = cb
        lock.unlock()
    }

    fileprivate func notifyInputWake() {
        lock.lock()
        let cb = inputWakeCb
        lock.unlock()
        cb?()
    }

    func hasHardwareKeyboard() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return hardwareKeyboardConnected || sawHardwareKey
    }

    func currentModifierFlags() -> UInt32 {
        lock.lock()
        defer { lock.unlock() }
        return modifierMask
    }

    func popInputEvent() -> String? {
        lock.lock()
        defer { lock.unlock() }
        guard !pendingInputEvents.isEmpty else { return nil }
        return pendingInputEvents.removeFirst()
    }

    func readPasteboardText() -> String? {
        let read: () -> String? = {
            let pb = UIPasteboard.general
            if let s = pb.string, !s.isEmpty {
                return s
            }
            if let u = pb.url {
                return u.absoluteString
            }
            return nil
        }
        return Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read)
    }

    private func enqueueInputEvent(_ ev: String) {
        lock.lock()
        if pendingInputEvents.count < 512 {
            pendingInputEvents.append(ev)
        }
        lock.unlock()
        notifyInputWake()
    }

    fileprivate func enqueuePaste(shift: Bool) {
        // Read UIPasteboard synchronously inside paste(_:) / Cmd+V so iOS 16+
        // treats the read as a direct user paste action.
        let text = readPasteboardText() ?? ""
        enqueueInputEvent("P:\(shift ? 1 : 0):\(text)")
    }

    fileprivate func enqueueSimpleAction(_ action: String) {
        enqueueInputEvent(action)
    }

    fileprivate func enqueueTextInput(_ text: String) {
        guard !text.isEmpty else { return }
        enqueueInputEvent("T:\(text)")
    }

    fileprivate func enqueueBackspace(count: Int) {
        let clamped = max(1, min(64, count))
        enqueueInputEvent("B:\(clamped)")
    }

    fileprivate func enqueueKeyTap(usage: Int, mods: UInt32) {
        lock.lock()
        if pendingInputEvents.count + 2 <= 512 {
            pendingInputEvents.append("D:\(usage):\(mods):")
            pendingInputEvents.append("U:\(usage):\(mods):")
        }
        lock.unlock()
        notifyInputWake()
    }

    fileprivate func dismissKeyboardFromBar() {
        lock.lock()
        inputBlurred = true
        lock.unlock()
        resignTextInputIfNeeded()
        UIApplication.shared.sendAction(
            #selector(UIResponder.resignFirstResponder),
            to: nil,
            from: nil,
            for: nil
        )
        notifyInputWake()
    }

    fileprivate func ensureTextInputView(in root: UIView) -> RustudioIosTextInputView {
        lock.lock()
        let hidden = nativeAccessoryHidden
        lock.unlock()
        if let existing = textInputView {
            existing.setNativeAccessoryHidden(hidden)
            if existing.superview !== root {
                existing.removeFromSuperview()
                existing.frame = root.bounds
                root.addSubview(existing)
            } else if existing.frame != root.bounds {
                existing.frame = root.bounds
            }
            return existing
        }
        let view = RustudioIosTextInputView(bridge: self)
        view.setNativeAccessoryHidden(hidden)
        view.frame = root.bounds
        root.addSubview(view)
        textInputView = view
        return view
    }

    @discardableResult
    fileprivate func activateTextInput(in root: UIView) -> Bool {
        guard Thread.isMainThread else { return false }
        guard root.window?.rootViewController?.presentedViewController == nil else { return false }
        let inputView = ensureTextInputView(in: root)
        if inputView.isFirstResponder {
            return true
        }
        return inputView.becomeFirstResponder()
    }

    fileprivate func resignTextInputIfNeeded() {
        guard Thread.isMainThread else { return }
        if let inputView = textInputView, inputView.isFirstResponder {
            inputView.resignFirstResponder()
        }
    }

    private func releaseAllHardwareKeys() {
        lock.lock()
        let held = heldKeyUsages
        heldKeyUsages.removeAll()
        heldModifierUsages.removeAll()
        let hadMods = modifierMask != 0
        modifierMask = 0
        for usage in held {
            if pendingInputEvents.count < 512 {
                pendingInputEvents.append("U:\(usage):0:")
            }
        }
        lock.unlock()
        if !held.isEmpty || hadMods {
            notifyInputWake()
        }
    }

    fileprivate func shouldInterceptWindow(_ window: UIWindow) -> Bool {
        guard window === activeWindow() else { return false }
        return window.rootViewController?.presentedViewController == nil
    }

    fileprivate func canPerformEditAction(_ action: Selector) -> Bool {
        if action == #selector(UIResponderStandardEditActions.paste(_:)) {
            return UIPasteboard.general.hasStrings || UIPasteboard.general.hasURLs
        }
        return action == #selector(UIResponderStandardEditActions.copy(_:))
            || action == #selector(UIResponderStandardEditActions.cut(_:))
            || action == #selector(UIResponderStandardEditActions.selectAll(_:))
    }

    private func installAppDelegateOpenURLHookIfNeeded() {
        guard Thread.isMainThread else { return }
        guard !openUrlHookInstalled else { return }
        guard let delegate = UIApplication.shared.delegate else { return }
        if delegate is RustudioAppDelegate {
            openUrlHookInstalled = true
            return
        }
        guard let delegateCls: AnyClass = object_getClass(delegate) else { return }
        openUrlHookInstalled = true

        let openSel = #selector(UIApplicationDelegate.application(_:open:options:))
        let hadMethod = class_getInstanceMethod(delegateCls, openSel) != nil
        let origImp = hadMethod ? class_getMethodImplementation(delegateCls, openSel) : nil
        let openBlock: @convention(block) (AnyObject, UIApplication, NSURL, NSDictionary) -> Bool = { obj, app, nsUrl, options in
            let url = nsUrl as URL
            if RustudioIosBridge.shared.handleIncomingOpenURL(url) {
                return true
            }
            if hadMethod, let origImp {
                let origFn = unsafeBitCast(origImp, to: OrigOpenUrlImp.self)
                return origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    openSel,
                    Unmanaged.passUnretained(app).toOpaque(),
                    Unmanaged.passUnretained(nsUrl).toOpaque(),
                    Unmanaged.passUnretained(options).toOpaque()
                )
            }
            return false
        }
        class_replaceMethod(delegateCls, openSel, imp_implementationWithBlock(openBlock), "B@:@@@")
        if !hadMethod {
            // Force UIKit to refresh its cached delegate `respondsToSelector:` bitmask.
            let app = UIApplication.shared
            app.delegate = nil
            app.delegate = delegate
        }
    }

    func noteLaunchURL(_ url: URL) {
        lock.lock()
        pendingLaunchURL = url
        lock.unlock()
    }

    func clearLaunchURL() {
        lock.lock()
        pendingLaunchURL = nil
        lock.unlock()
    }

    private func flushPendingLaunchURLIfNeeded() {
        lock.lock()
        let url = pendingLaunchURL
        pendingLaunchURL = nil
        lock.unlock()
        if let url {
            _ = handleIncomingOpenURL(url)
        }
    }

    private func enqueuePendingOpenPath(_ path: String) {
        lock.lock()
        if !pendingOpenPaths.contains(path) {
            pendingOpenPaths.append(path)
        }
        lock.unlock()
        notifyInputWake()
    }

    func handleIncomingOpenURL(_ url: URL) -> Bool {
        guard url.isFileURL else { return false }
        let ext = url.pathExtension.lowercased()
        let supported = ["rbxl", "rbxlx", "rbxm", "rbxmx", "lua", "luau"]
        guard supported.contains(ext) else {
            NSLog("[RustudioIosBridge] handleIncomingOpenURL: ignoring unsupported file %@", url.path)
            return false
        }

        let sourceKey = url.resolvingSymlinksInPath().standardizedFileURL.path
        let now = Date()
        lock.lock()
        if lastHandledOpenURLPath == sourceKey,
           let lastAt = lastHandledOpenURLAt,
           now.timeIntervalSince(lastAt) < 2.0
        {
            lock.unlock()
            return true
        }
        lastHandledOpenURLPath = sourceKey
        lastHandledOpenURLAt = now
        lock.unlock()

        // Local Inbox files are already inside our container; import synchronously
        // so `scanInbox()` on `didBecomeActive` cannot race with us.
        if let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first {
            let inboxPrefix = docs
                .appendingPathComponent("Inbox", isDirectory: true)
                .resolvingSymlinksInPath()
                .standardizedFileURL
                .path + "/"
            if sourceKey.hasPrefix(inboxPrefix) {
                let importedPath = retainScopedURL(url)
                if sourceKey != importedPath {
                    try? FileManager.default.removeItem(atPath: sourceKey)
                }
                enqueuePendingOpenPath(importedPath)
                return true
            }
        }

        // In-place URLs from Files / iCloud / FileProvider may need to materialize
        // from iCloud or copy a large .rbxl. Start security-scoped access before
        // returning from `application(_:open:options:)`, then run the coordinated
        // copy off the main thread so UIKit launch/resume is never blocked.
        let accessed = url.startAccessingSecurityScopedResource()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else {
                if accessed {
                    url.stopAccessingSecurityScopedResource()
                }
                return
            }
            let importedPath = self.importScopedFile(url, accessed: accessed)
            self.enqueuePendingOpenPath(importedPath)
        }
        return true
    }

    private func installInputHooksIfNeeded() {
        guard Thread.isMainThread else { return }
        installAppDelegateOpenURLHookIfNeeded()
        guard let win = activeWindow() else { return }

        NativeMouse.shared.attach(to: win)
        if !editActionHooksInstalled, let root = win.rootViewController?.view {
            editActionHooksInstalled = true
            let viewCls: AnyClass = type(of: root)
            let canPerformSel = #selector(UIResponder.canPerformAction(_:withSender:))
            let origCanPerform = class_getMethodImplementation(viewCls, canPerformSel)
            let canPerformBlock: @convention(block) (AnyObject, Selector, AnyObject?) -> Bool = { obj, action, sender in
                if RustudioIosBridge.shared.canPerformEditAction(action) {
                    return true
                }
                guard let origCanPerform else { return false }
                let origFn = unsafeBitCast(origCanPerform, to: OrigCanPerformImp.self)
                return origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    canPerformSel,
                    action,
                    sender.map { Unmanaged.passUnretained($0).toOpaque() }
                )
            }
            class_replaceMethod(viewCls, canPerformSel, imp_implementationWithBlock(canPerformBlock), "B@::@")

            let pasteBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueuePaste(shift: false)
            }
            let copyBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:copy")
            }
            let cutBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:cut")
            }
            let selectAllBlock: @convention(block) (AnyObject, AnyObject?) -> Void = { _, _ in
                RustudioIosBridge.shared.enqueueSimpleAction("A:select_all")
            }
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.paste(_:)), imp_implementationWithBlock(pasteBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.copy(_:)), imp_implementationWithBlock(copyBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.cut(_:)), imp_implementationWithBlock(cutBlock), "v@:@")
            class_replaceMethod(viewCls, #selector(UIResponderStandardEditActions.selectAll(_:)), imp_implementationWithBlock(selectAllBlock), "v@:@")
        }

        if !responderHooksInstalled, let root = win.rootViewController?.view {
            responderHooksInstalled = true
            let viewCls: AnyClass = type(of: root)

            let becomeSel = #selector(UIResponder.becomeFirstResponder)
            let origBecome = class_getMethodImplementation(viewCls, becomeSel)
            let becomeBlock: @convention(block) (AnyObject) -> Bool = { obj in
                let bridge = RustudioIosBridge.shared
                if let view = obj as? UIView,
                   !bridge.isRedirectingFirstResponder,
                   view.window?.rootViewController?.presentedViewController == nil
                {
                    bridge.isRedirectingFirstResponder = true
                    defer { bridge.isRedirectingFirstResponder = false }
                    if bridge.activateTextInput(in: view) {
                        return true
                    }
                }
                guard let origBecome else { return false }
                let origFn = unsafeBitCast(origBecome, to: OrigBoolNoArgImp.self)
                return origFn(Unmanaged.passUnretained(obj).toOpaque(), becomeSel)
            }
            class_replaceMethod(viewCls, becomeSel, imp_implementationWithBlock(becomeBlock), "B@:")

            let resignSel = #selector(UIResponder.resignFirstResponder)
            let origResign = class_getMethodImplementation(viewCls, resignSel)
            let resignBlock: @convention(block) (AnyObject) -> Bool = { obj in
                let bridge = RustudioIosBridge.shared
                if !bridge.isRedirectingFirstResponder {
                    bridge.isRedirectingFirstResponder = true
                    bridge.resignTextInputIfNeeded()
                    bridge.isRedirectingFirstResponder = false
                }
                guard let origResign else { return true }
                let origFn = unsafeBitCast(origResign, to: OrigBoolNoArgImp.self)
                return origFn(Unmanaged.passUnretained(obj).toOpaque(), resignSel)
            }
            class_replaceMethod(viewCls, resignSel, imp_implementationWithBlock(resignBlock), "B@:")
        }

        if !windowInputHooksInstalled {
            windowInputHooksInstalled = true
            let winCls: AnyClass = type(of: win)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesBegan(_:with:)), phase: 0)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesEnded(_:with:)), phase: 1)
            installPressHook(cls: winCls, selector: #selector(UIResponder.pressesCancelled(_:with:)), phase: 2)
        }
    }

    private func installPressHook(cls: AnyClass, selector: Selector, phase: UInt8) {
        let origImp = class_getMethodImplementation(cls, selector)
        let block: @convention(block) (AnyObject, NSSet, UIPressesEvent?) -> Void = { obj, presses, event in
            let forward: (NSSet) -> Void = { set in
                guard let origImp else { return }
                let origFn = unsafeBitCast(origImp, to: OrigPressesImp.self)
                origFn(
                    Unmanaged.passUnretained(obj).toOpaque(),
                    selector,
                    Unmanaged.passUnretained(set).toOpaque(),
                    event.map { Unmanaged.passUnretained($0).toOpaque() }
                )
            }
            guard let window = obj as? UIWindow, RustudioIosBridge.shared.shouldInterceptWindow(window) else {
                forward(presses)
                return
            }
            let unhandled = RustudioIosBridge.shared.handlePresses(window: window, presses: presses, phase: phase)
            if !unhandled.isEmpty {
                forward(unhandled as NSSet)
            }
        }
        class_replaceMethod(cls, selector, imp_implementationWithBlock(block), "v@:@@")
    }

    private static func maskFromFlags(_ flags: UIKeyModifierFlags) -> UInt32 {
        var m: UInt32 = 0
        if flags.contains(.shift) { m |= 1 }
        if flags.contains(.control) { m |= 2 }
        if flags.contains(.alternate) { m |= 4 }
        if flags.contains(.command) { m |= 8 }
        return m
    }

    private static func maskFromModifierUsages(_ usages: Set<Int>) -> UInt32 {
        var m: UInt32 = 0
        if usages.contains(0xE1) || usages.contains(0xE5) { m |= 1 }
        if usages.contains(0xE0) || usages.contains(0xE4) { m |= 2 }
        if usages.contains(0xE2) || usages.contains(0xE6) { m |= 4 }
        if usages.contains(0xE3) || usages.contains(0xE7) { m |= 8 }
        return m
    }

    private static func isMappedHidUsage(_ u: Int) -> Bool {
        (0x04...0x1D).contains(u)
            || (0x1E...0x31).contains(u)
            || (0x33...0x38).contains(u)
            || (0x3A...0x45).contains(u)
            || (0x49...0x52).contains(u)
            || u == 0x54
            || (0x56...0x63).contains(u)
    }

    private static func isTextControlKey(_ u: Int) -> Bool {
        u == 0x29 || u == 0x2B || (0x3A...0x45).contains(u) || (0x49...0x52).contains(u)
    }

    private static func logicalTag(_ key: UIKey) -> String {
        let s = key.charactersIgnoringModifiers
        if s.count == 1, let sc = s.unicodeScalars.first, sc.isASCII, sc.value >= 0x21, sc.value <= 0x7E {
            return s
        }
        return ""
    }

    fileprivate func handlePresses(window: UIWindow, presses: NSSet, phase: UInt8) -> Set<UIPress> {
        var unhandled = Set<UIPress>()
        let textFocused =
            (window.rootViewController?.view?.isFirstResponder == true)
            || (textInputView?.isFirstResponder == true)
        let hasMarkedText = textInputView?.hasActiveMarkedText == true
        var wakeNeeded = false

        for case let press as UIPress in presses {
            guard let key = press.key else {
                unhandled.insert(press)
                continue
            }
            let usage = Int(key.keyCode.rawValue)

            // Pure modifier keys (Left/Right Ctrl, Shift, Alt, Command):
            // Track live modifierMask and still forward to super so UIKeyInput
            // knows Shift/Option state while typing into focused text fields.
            if (0xE0...0xE7).contains(usage) {
                lock.lock()
                if phase == 0 {
                    sawHardwareKey = true
                    heldModifierUsages.insert(usage)
                } else {
                    heldModifierUsages.remove(usage)
                }
                modifierMask = Self.maskFromModifierUsages(heldModifierUsages)
                lock.unlock()
                wakeNeeded = true
                unhandled.insert(press)
                continue
            }

            // KeyUp / Cancelled: always match any key we consumed on KeyDown,
            // even if focus changed in between, so keys never stick.
            if phase != 0 {
                let mods = Self.maskFromFlags(key.modifierFlags)
                lock.lock()
                let wasHeld = heldKeyUsages.remove(usage) != nil
                modifierMask = mods
                if wasHeld && pendingInputEvents.count < 512 {
                    pendingInputEvents.append("U:\(usage):\(mods):\(Self.logicalTag(key))")
                }
                lock.unlock()
                if wasHeld {
                    wakeNeeded = true
                } else {
                    unhandled.insert(press)
                }
                continue
            }

            // KeyDown (phase == 0)
            let mods = Self.maskFromFlags(key.modifierFlags)
            lock.lock()
            sawHardwareKey = true
            modifierMask = mods
            lock.unlock()

            // Cmd/Ctrl+V / Cmd/Ctrl+Shift+V / Cmd/Ctrl+C / Cmd/Ctrl+X (regardless of text focus)
            if (mods & (2 | 8)) != 0 && (mods & 4) == 0 {
                let ch = key.charactersIgnoringModifiers.lowercased()
                if ch == "v" || usage == 0x19 {
                    enqueuePaste(shift: (mods & 1) != 0)
                    continue
                }
                if (ch == "c" || usage == 0x06) && (mods & 1) == 0 {
                    enqueueSimpleAction("A:copy")
                    continue
                }
                if (ch == "x" || usage == 0x1B) && (mods & 1) == 0 {
                    enqueueSimpleAction("A:cut")
                    continue
                }
            }

            guard Self.isMappedHidUsage(usage) else {
                unhandled.insert(press)
                continue
            }

            if textFocused {
                // Let `RustudioIosTextInputView` (`UITextInput`) handle plain/Shift/Option
                // typing and plain/Shift Backspace (preserves dead keys, accents, CJK
                // composition, and OS key-repeat with zero double-input).
                // Intercept plain Return directly unless an IME composition is active, so
                // iPadOS hardware keyboard Return can never be dropped by focus navigation.
                let interceptInText =
                    (mods & (2 | 8)) != 0
                    || Self.isTextControlKey(usage)
                    || ((usage == 0x28 || usage == 0x58) && (mods != 0 || !hasMarkedText))
                    || (usage == 0x2A && (mods & (2 | 4 | 8)) != 0)
                if !interceptInText {
                    unhandled.insert(press)
                    continue
                }
            }

            lock.lock()
            heldKeyUsages.insert(usage)
            if pendingInputEvents.count < 512 {
                pendingInputEvents.append("D:\(usage):\(mods):\(Self.logicalTag(key))")
            }
            lock.unlock()
            wakeNeeded = true
        }

        if wakeNeeded {
            notifyInputWake()
        }
        return unhandled
    }

    private func scanInbox() {
        guard let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first else {
            return
        }
        let inbox = docs.appendingPathComponent("Inbox", isDirectory: true)
        guard let items = try? FileManager.default.contentsOfDirectory(
            at: inbox,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else { return }

        let importedDir = docs.appendingPathComponent("Imported", isDirectory: true)
        try? FileManager.default.createDirectory(at: importedDir, withIntermediateDirectories: true)

        for src in items {
            let ext = src.pathExtension.lowercased()
            guard ["rbxl", "rbxlx", "rbxm", "rbxmx"].contains(ext) else { continue }
            var dest = importedDir.appendingPathComponent(src.lastPathComponent)
            if FileManager.default.fileExists(atPath: dest.path) {
                let stem = src.deletingPathExtension().lastPathComponent
                let stamp = Int(Date().timeIntervalSince1970)
                dest = importedDir.appendingPathComponent("\(stem)-\(stamp).\(ext)")
            }
            if (try? FileManager.default.moveItem(at: src, to: dest)) != nil {
                lock.lock()
                pendingOpenPaths.append(dest.path)
                lock.unlock()
            }
        }
    }

    func activeWindow() -> UIWindow? {
        for scene in UIApplication.shared.connectedScenes {
            guard let windowScene = scene as? UIWindowScene else { continue }
            if let key = windowScene.windows.first(where: { $0.isKeyWindow }) {
                return key
            }
            if let first = windowScene.windows.first {
                return first
            }
        }
        return nil
    }

    func topViewController() -> UIViewController? {
        guard var vc = activeWindow()?.rootViewController else { return nil }
        while let presented = vc.presentedViewController {
            vc = presented
        }
        return vc
    }

    func safeInsets() -> (Float, Float, Float, Float) {
        if Thread.isMainThread {
            configureTextInputTraitsIfNeeded()
            if let win = activeWindow() {
                let insets = win.safeAreaInsets
                var l = Float(insets.left)
                let t = Float(insets.top)
                var r = Float(insets.right)
                let b = Float(insets.bottom)
                // iOS reports symmetrical horizontal safe-area insets in landscape
                // (e.g. 47-59pt on both left and right) even though the notch /
                // Dynamic Island is only on one edge. Keep full clearance on the
                // hardware-cutout edge and trim the opposite edge to 8pt so HUD
                // bars and docked drawers sit cleanly near the screen edge.
                // (`play_safe_insets_dp` still takes `l.max(r)` for symmetrical
                // Roblox Play mode.)
                if l > 24.0 && r > 24.0 && abs(l - r) < 4.0 {
                    switch win.windowScene?.interfaceOrientation {
                    case .landscapeRight:
                        // Top of phone (notch/Dynamic Island) is on the left edge.
                        r = min(r, 8.0)
                    case .landscapeLeft:
                        // Top of phone (notch/Dynamic Island) is on the right edge.
                        l = min(l, 8.0)
                    default:
                        break
                    }
                }
                let cur = (l, t, r, b)
                lock.lock()
                cachedSafeInsets = cur
                lock.unlock()
                return cur
            }
        }
        lock.lock()
        defer { lock.unlock() }
        return cachedSafeInsets
    }

    func imeHeight() -> Float {
        lock.lock()
        defer { lock.unlock() }
        return imeHeightDp
    }

    func takeInputBlurred() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let v = inputBlurred
        inputBlurred = false
        return v
    }

    func lowMemory() -> Bool {
        let avail = os_proc_available_memory()
        if avail > 0 && avail < 160 * 1024 * 1024 {
            return true
        }
        lock.lock()
        defer { lock.unlock() }
        // Consume each UIApplicationDidReceiveMemoryWarningNotification once
        // instead of keeping it latched true for 15s (which triggered repeated
        // stop-the-world GC/cache trims every 5s even with 600+ MiB free).
        if lastMemoryWarning != nil {
            lastMemoryWarning = nil
            return true
        }
        return false
    }

    func takePendingOpenPath() -> String? {
        lock.lock()
        defer { lock.unlock() }
        guard !pendingOpenPaths.isEmpty else { return nil }
        return pendingOpenPaths.removeFirst()
    }

    func retainScopedURL(_ url: URL) -> String {
        let accessed = url.startAccessingSecurityScopedResource()
        return importScopedFile(url, accessed: accessed)
    }

    private func importScopedFile(_ url: URL, accessed: Bool) -> String {
        let resolvedURL = url.resolvingSymlinksInPath().standardizedFileURL
        let resolvedPath = resolvedURL.path
        let fm = FileManager.default

        let retainAndReturnOriginal: () -> String = {
            if accessed {
                self.lock.lock()
                self.activeScopedURLs.append(url)
                self.lock.unlock()
            }
            return resolvedPath
        }
        let releaseAccess: () -> Void = {
            if accessed {
                url.stopAccessingSecurityScopedResource()
            }
        }

        // Directories (folder picker / Save-to-Folder) stay live via security-scoped URL.
        var isDir: ObjCBool = false
        let exists = fm.fileExists(atPath: resolvedPath, isDirectory: &isDir)
        let resourceIsDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory)
            ?? (try? resolvedURL.resourceValues(forKeys: [.isDirectoryKey]).isDirectory)
            ?? false
        if (exists && isDir.boolValue) || resourceIsDir || resolvedURL.hasDirectoryPath {
            return retainAndReturnOriginal()
        }

        // Unconditionally copy every picked/opened non-directory file into
        // `Documents/Imported/pick_<ms>/<filename>` via NSFileCoordinator so
        // iCloud/FileProvider downloads complete and UIKit sandbox/tmp purges
        // never invalidate the path before Rust opens it asynchronously.
        guard let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first else {
            NSLog("[RustudioIosBridge] importScopedFile: missing Documents directory for %@", resolvedPath)
            return retainAndReturnOriginal()
        }
        let imported = docs.appendingPathComponent("Imported", isDirectory: true)
        let stamp = Int64(Date().timeIntervalSince1970 * 1000.0)
        let rawName = resolvedURL.lastPathComponent.isEmpty ? url.lastPathComponent : resolvedURL.lastPathComponent
        let fileName = rawName.isEmpty ? "imported_file" : rawName
        var slotDir = imported.appendingPathComponent("pick_\(stamp)", isDirectory: true)
        if fm.fileExists(atPath: slotDir.appendingPathComponent(fileName).path) {
            lock.lock()
            pickSequence &+= 1
            let seq = pickSequence
            lock.unlock()
            slotDir = imported.appendingPathComponent("pick_\(stamp)_\(seq)", isDirectory: true)
        }
        do {
            try fm.createDirectory(at: slotDir, withIntermediateDirectories: true)
        } catch {
            NSLog("[RustudioIosBridge] importScopedFile: createDirectory failed for %@: %@", slotDir.path, error.localizedDescription)
            return retainAndReturnOriginal()
        }

        let dest = slotDir.appendingPathComponent(fileName)
        var coordinatorError: NSError?
        var copyError: Error?
        var copiedPath: String?

        let coordinator = NSFileCoordinator(filePresenter: nil)
        coordinator.coordinate(readingItemAt: url, options: [], error: &coordinatorError) { coordinatedURL in
            let srcURL = coordinatedURL.resolvingSymlinksInPath().standardizedFileURL
            do {
                if fm.fileExists(atPath: dest.path) {
                    try fm.removeItem(at: dest)
                }
                try fm.copyItem(at: srcURL, to: dest)
                copiedPath = dest.path
            } catch let firstErr {
                do {
                    let data = try Data(contentsOf: srcURL)
                    try data.write(to: dest, options: .atomic)
                    copiedPath = dest.path
                } catch let secondErr {
                    copyError = secondErr
                    NSLog(
                        "[RustudioIosBridge] importScopedFile: coordinated copy failed for %@ (copyItem: %@, Data: %@)",
                        srcURL.path,
                        firstErr.localizedDescription,
                        secondErr.localizedDescription
                    )
                }
            }
        }

        if let coordinatorError {
            NSLog(
                "[RustudioIosBridge] importScopedFile: NSFileCoordinator error for %@: %@",
                url.path,
                coordinatorError.localizedDescription
            )
        }
        if let copiedPath {
            releaseAccess()
            return copiedPath
        }

        if coordinatorError != nil || copyError != nil {
            do {
                if fm.fileExists(atPath: dest.path) {
                    try fm.removeItem(at: dest)
                }
                try fm.copyItem(at: resolvedURL, to: dest)
                releaseAccess()
                return dest.path
            } catch let directCopyErr {
                do {
                    let data = try Data(contentsOf: resolvedURL)
                    try data.write(to: dest, options: .atomic)
                    releaseAccess()
                    return dest.path
                } catch let directDataErr {
                    NSLog(
                        "[RustudioIosBridge] importScopedFile: direct fallback copy failed for %@ (copyItem: %@, Data: %@)",
                        resolvedPath,
                        directCopyErr.localizedDescription,
                        directDataErr.localizedDescription
                    )
                }
            }
        }
        return retainAndReturnOriginal()
    }

    func showKeyboard() {
        lock.lock()
        inputBlurred = false
        lock.unlock()
        DispatchQueue.main.async {
            self.configureTextInputTraitsIfNeeded()
            if let root = self.activeWindow()?.rootViewController?.view {
                self.activateTextInput(in: root)
            }
        }
    }

    func hideKeyboard() {
        DispatchQueue.main.async {
            self.resignTextInputIfNeeded()
            UIApplication.shared.sendAction(
                #selector(UIResponder.resignFirstResponder),
                to: nil,
                from: nil,
                for: nil
            )
        }
    }

    func setKeyboardAccessoryHidden(_ hidden: Bool) {
        lock.lock()
        let changed = nativeAccessoryHidden != hidden
        nativeAccessoryHidden = hidden
        lock.unlock()
        guard changed else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let current = self.nativeAccessoryHidden
            self.lock.unlock()
            self.textInputView?.setNativeAccessoryHidden(current)
        }
    }

    func setOrientation(mode: UInt8) {
        DispatchQueue.main.async {
            guard #available(iOS 16.0, *) else { return }
            guard let scene = self.activeWindow()?.windowScene else { return }
            let mask: UIInterfaceOrientationMask
            switch mode {
            case 1: mask = .landscape
            case 2: mask = .portrait
            case 3:
                switch scene.interfaceOrientation {
                case .portrait: mask = .portrait
                case .portraitUpsideDown: mask = .portraitUpsideDown
                case .landscapeLeft: mask = .landscapeLeft
                case .landscapeRight: mask = .landscapeRight
                default: mask = .allButUpsideDown
                }
            default: mask = .allButUpsideDown
            }
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: mask)) { _ in }
        }
    }

    func haptic(kind: UInt8) {
        DispatchQueue.main.async {
            switch kind {
            case 0:
                let g = UISelectionFeedbackGenerator()
                g.prepare()
                g.selectionChanged()
            case 1:
                let g = UIImpactFeedbackGenerator(style: .light)
                g.prepare()
                g.impactOccurred()
            case 2:
                let g = UIImpactFeedbackGenerator(style: .heavy)
                g.prepare()
                g.impactOccurred()
            default:
                let g = UINotificationFeedbackGenerator()
                g.prepare()
                g.notificationOccurred(.success)
            }
        }
    }

    func shareText(title: String, text: String) -> Bool {
        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else { return }
            let vc = UIActivityViewController(activityItems: [text], applicationActivities: nil)
            if !title.isEmpty {
                vc.setValue(title, forKey: "subject")
            }
            if let pop = vc.popoverPresentationController {
                pop.sourceView = presenter.view
                pop.sourceRect = CGRect(
                    x: presenter.view.bounds.midX,
                    y: presenter.view.bounds.midY,
                    width: 1,
                    height: 1
                )
            }
            presenter.present(vc, animated: true)
        }
        return true
    }

    func openURL(_ urlStr: String) {
        guard let url = URL(string: urlStr) else { return }
        DispatchQueue.main.async {
            UIApplication.shared.open(url, options: [:], completionHandler: nil)
        }
    }

    func presentAlert(title: String, body: String) {
        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else { return }
            let alert = UIAlertController(title: title, message: body, preferredStyle: .alert)
            alert.addAction(UIAlertAction(title: "OK", style: .default))
            presenter.present(alert, animated: true)
        }
    }

    /// Blocking worker-thread entry point for file/folder pickers and Save dialogs.
    func runFileDialog(mode: UInt8, title: String, defaultName: String, extensionsCsv: String) -> String? {
        if Thread.isMainThread {
            return nil
        }
        let sem = DispatchSemaphore(value: 0)
        var resultPaths: [String] = []

        DispatchQueue.main.async {
            guard let presenter = self.topViewController() else {
                sem.signal()
                return
            }

            if mode == 3 {
                self.presentSaveDialog(
                    on: presenter,
                    title: title.isEmpty ? "Save File" : title,
                    defaultName: defaultName.isEmpty ? "place.rbxl" : defaultName
                ) { chosen in
                    if let chosen { resultPaths = [chosen] }
                    sem.signal()
                }
                return
            }

            let allowMulti = (mode == 1)
            let isFolder = (mode == 2)
            let types: [UTType] = isFolder ? [.folder] : self.contentTypes(from: extensionsCsv)
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: types, asCopy: !isFolder)
            picker.allowsMultipleSelection = allowMulti
            picker.shouldShowFileExtensions = true

            let coord = DocumentPickerCoordinator { [weak self] urls in
                guard let self else {
                    sem.signal()
                    return
                }
                resultPaths = urls.map { self.retainScopedURL($0) }
                self.activePickerDelegate = nil
                sem.signal()
            }
            self.activePickerDelegate = coord
            picker.delegate = coord
            picker.presentationController?.delegate = coord
            presenter.present(picker, animated: true)
        }

        sem.wait()
        return resultPaths.isEmpty ? nil : resultPaths.joined(separator: "\n")
    }

    private func presentSaveDialog(
        on presenter: UIViewController,
        title: String,
        defaultName: String,
        completion: @escaping (String?) -> Void
    ) {
        let alert = UIAlertController(
            title: title,
            message: "Save to On My iPhone/iPad > Rustudio, or choose any folder in the Files app.",
            preferredStyle: .alert
        )
        alert.addTextField { tf in
            tf.text = defaultName
            tf.placeholder = "filename"
            tf.clearButtonMode = .whileEditing
        }

        alert.addAction(UIAlertAction(title: "Save to Files…", style: .default) { [weak self, weak alert] _ in
            guard let self else {
                completion(nil)
                return
            }
            let raw = alert?.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            var safeName = (raw.isEmpty ? defaultName : raw).replacingOccurrences(of: "/", with: "_")
            if safeName.hasPrefix(".") {
                safeName = "file" + safeName
            }
            let stamp = Int64(Date().timeIntervalSince1970 * 1000.0)
            self.lock.lock()
            self.pickSequence &+= 1
            let seq = self.pickSequence
            self.lock.unlock()
            let fm = FileManager.default
            let stageDir = fm.temporaryDirectory.appendingPathComponent(
                "rustudio_export_\(stamp)_\(seq)",
                isDirectory: true
            )
            do {
                try fm.createDirectory(at: stageDir, withIntermediateDirectories: true)
            } catch {
                NSLog("[RustudioIosBridge] presentSaveDialog: createDirectory failed for %@: %@", stageDir.path, error.localizedDescription)
                completion(nil)
                return
            }
            let stagedPath = stageDir.appendingPathComponent(safeName).path
            self.watchAndPresentExportPicker(stageDir: stageDir, expectedName: safeName)
            completion(stagedPath)
        })

        alert.addAction(UIAlertAction(title: "Save to Rustudio Folder", style: .default) { [weak alert] _ in
            let raw = alert?.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let safeName = (raw.isEmpty ? defaultName : raw).replacingOccurrences(of: "/", with: "_")
            guard let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first else {
                completion(nil)
                return
            }
            try? FileManager.default.createDirectory(at: docs, withIntermediateDirectories: true)
            completion(docs.appendingPathComponent(safeName).path)
        })

        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in
            completion(nil)
        })

        presenter.present(alert, animated: true)
    }

    private func watchAndPresentExportPicker(stageDir: URL, expectedName: String) {
        let expectedStem = (expectedName as NSString).deletingPathExtension
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let fm = FileManager.default
            let deadline = Date().addingTimeInterval(300.0)
            var prevSignature: String?
            var stablePolls = 0

            while Date() < deadline {
                Thread.sleep(forTimeInterval: 0.12)
                guard let items = try? fm.contentsOfDirectory(
                    at: stageDir,
                    includingPropertiesForKeys: [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey],
                    options: []
                ), !items.isEmpty else {
                    prevSignature = nil
                    stablePolls = 0
                    continue
                }

                var hasTmp = false
                var ready: [(url: URL, name: String, size: Int, mtime: TimeInterval)] = []
                var totalBytes = 0

                for item in items {
                    let name = item.lastPathComponent
                    if name.hasSuffix(".tmp") || name.hasPrefix(".rustudio_") {
                        hasTmp = true
                        continue
                    }
                    if name.hasPrefix(".") {
                        continue
                    }
                    let vals = try? item.resourceValues(
                        forKeys: [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
                    )
                    guard vals?.isRegularFile == true else { continue }
                    let size = vals?.fileSize ?? 0
                    let mtime = vals?.contentModificationDate?.timeIntervalSince1970 ?? 0
                    totalBytes += size
                    ready.append((url: item, name: name, size: size, mtime: mtime))
                }

                if hasTmp || ready.isEmpty || totalBytes <= 0 {
                    prevSignature = nil
                    stablePolls = 0
                    continue
                }

                ready.sort { a, b in
                    let aPrimary = (a.name == expectedName)
                        || (!expectedStem.isEmpty && a.name.hasPrefix(expectedStem))
                    let bPrimary = (b.name == expectedName)
                        || (!expectedStem.isEmpty && b.name.hasPrefix(expectedStem))
                    if aPrimary != bPrimary { return aPrimary }
                    return a.name < b.name
                }

                let sig = ready.map { "\($0.name):\($0.size):\($0.mtime)" }.joined(separator: "|")
                if sig == prevSignature {
                    stablePolls += 1
                    if stablePolls >= 2 {
                        let urls = ready.map { $0.url }
                        DispatchQueue.main.async {
                            guard let self else {
                                try? FileManager.default.removeItem(at: stageDir)
                                return
                            }
                            self.presentExportPicker(urls: urls, stageDir: stageDir, attempt: 0)
                        }
                        return
                    }
                } else {
                    prevSignature = sig
                    stablePolls = 0
                }
            }

            try? fm.removeItem(at: stageDir)
        }
    }

    private func presentExportPicker(urls: [URL], stageDir: URL, attempt: Int) {
        guard Thread.isMainThread else {
            DispatchQueue.main.async { [weak self] in
                self?.presentExportPicker(urls: urls, stageDir: stageDir, attempt: attempt)
            }
            return
        }
        guard let presenter = self.topViewController(),
              !presenter.isBeingDismissed,
              !presenter.isBeingPresented,
              !(presenter is UIAlertController)
        else {
            if attempt < 25 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
                    self?.presentExportPicker(urls: urls, stageDir: stageDir, attempt: attempt + 1)
                }
            } else {
                try? FileManager.default.removeItem(at: stageDir)
            }
            return
        }

        let picker = UIDocumentPickerViewController(forExporting: urls, asCopy: true)
        picker.shouldShowFileExtensions = true
        let coord = DocumentPickerCoordinator { [weak self] _ in
            self?.activeExportPickerDelegate = nil
            try? FileManager.default.removeItem(at: stageDir)
        }
        self.activeExportPickerDelegate = coord
        picker.delegate = coord
        picker.presentationController?.delegate = coord
        presenter.present(picker, animated: true)
    }

    private func contentTypes(from csv: String) -> [UTType] {
        let exts = csv
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
            .filter { !$0.isEmpty && $0 != "*" }
        if exts.isEmpty {
            return [.item]
        }
        var out: [UTType] = []
        for ext in exts {
            if let ut = UTType(filenameExtension: ext), !out.contains(ut) {
                out.append(ut)
            }
        }
        // Always include generic data/item UTIs: even declared Info.plist extensions
        // (.rbxl/.rbxlx/.rbxm/.rbxmx/.luau) downloaded via Safari/Discord/iCloud
        // frequently arrive tagged as public.data and would otherwise be greyed out.
        if !out.contains(.data) {
            out.append(.data)
        }
        if !out.contains(.item) {
            out.append(.item)
        }
        return out
    }
}

private final class DocumentPickerCoordinator: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    private let completion: ([URL]) -> Void
    private var completed = false

    init(completion: @escaping ([URL]) -> Void) {
        self.completion = completion
    }

    private func finish(_ urls: [URL]) {
        guard !completed else { return }
        completed = true
        completion(urls)
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        finish(urls)
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        finish([])
    }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        finish([])
    }
}

private func dupCString(_ s: String?) -> UnsafeMutablePointer<CChar>? {
    guard let s, !s.isEmpty else { return nil }
    return strdup(s)
}

@_cdecl("rustudio_ios_init_bridge")
public func rustudio_ios_init_bridge() {
    RustudioIosBridge.shared.install()
}

@_cdecl("rustudio_ios_free_str")
public func rustudio_ios_free_str(_ ptr: UnsafeMutablePointer<CChar>?) {
    if let ptr {
        free(ptr)
    }
}

@_cdecl("rustudio_ios_safe_insets")
public func rustudio_ios_safe_insets(_ outLtrb: UnsafeMutablePointer<Float>?) {
    guard let outLtrb else { return }
    let (l, t, r, b) = RustudioIosBridge.shared.safeInsets()
    outLtrb[0] = l
    outLtrb[1] = t
    outLtrb[2] = r
    outLtrb[3] = b
}

@_cdecl("rustudio_ios_ime_height")
public func rustudio_ios_ime_height() -> Float {
    RustudioIosBridge.shared.imeHeight()
}

@_cdecl("rustudio_ios_take_input_blurred")
public func rustudio_ios_take_input_blurred() -> Bool {
    RustudioIosBridge.shared.takeInputBlurred()
}

@_cdecl("rustudio_ios_show_keyboard")
public func rustudio_ios_show_keyboard() {
    RustudioIosBridge.shared.showKeyboard()
}

@_cdecl("rustudio_ios_hide_keyboard")
public func rustudio_ios_hide_keyboard() {
    RustudioIosBridge.shared.hideKeyboard()
}

@_cdecl("rustudio_ios_set_keyboard_accessory_hidden")
public func rustudio_ios_set_keyboard_accessory_hidden(_ hidden: Bool) {
    RustudioIosBridge.shared.setKeyboardAccessoryHidden(hidden)
}

@_cdecl("rustudio_ios_set_orientation")
public func rustudio_ios_set_orientation(_ mode: UInt8) {
    RustudioIosBridge.shared.setOrientation(mode: mode)
}

@_cdecl("rustudio_ios_haptic")
public func rustudio_ios_haptic(_ kind: UInt8) {
    RustudioIosBridge.shared.haptic(kind: kind)
}

@_cdecl("rustudio_ios_clipboard_set")
public func rustudio_ios_clipboard_set(_ text: UnsafePointer<CChar>?) {
    guard let text else { return }
    let s = String(cString: text)
    if Thread.isMainThread {
        UIPasteboard.general.string = s
    } else {
        DispatchQueue.main.async {
            UIPasteboard.general.string = s
        }
    }
}

@_cdecl("rustudio_ios_clipboard_get")
public func rustudio_ios_clipboard_get() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.readPasteboardText())
}

@_cdecl("rustudio_ios_share_text")
public func rustudio_ios_share_text(
    _ title: UnsafePointer<CChar>?,
    _ text: UnsafePointer<CChar>?
) -> Bool {
    let t = title.map { String(cString: $0) } ?? ""
    let b = text.map { String(cString: $0) } ?? ""
    return RustudioIosBridge.shared.shareText(title: t, text: b)
}

@_cdecl("rustudio_ios_open_url")
public func rustudio_ios_open_url(_ url: UnsafePointer<CChar>?) {
    guard let url else { return }
    RustudioIosBridge.shared.openURL(String(cString: url))
}

@_cdecl("rustudio_ios_low_memory")
public func rustudio_ios_low_memory() -> Bool {
    RustudioIosBridge.shared.lowMemory()
}

@_cdecl("rustudio_ios_memory_stats")
public func rustudio_ios_memory_stats(
    _ outFootprintMb: UnsafeMutablePointer<UInt64>?,
    _ outAvailMb: UnsafeMutablePointer<UInt64>?
) {
    var info = task_vm_info_data_t()
    var count = mach_msg_type_number_t(
        MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size
    )
    let kr = withUnsafeMutablePointer(to: &info) { ptr in
        ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { intPtr in
            task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), intPtr, &count)
        }
    }
    let footprintBytes: UInt64 = (kr == KERN_SUCCESS) ? UInt64(info.phys_footprint) : 0
    let availBytes = UInt64(os_proc_available_memory())
    outFootprintMb?.pointee = footprintBytes >> 20
    outAvailMb?.pointee = availBytes >> 20
}

private let cachedMetalDevice: MTLDevice? = MTLCreateSystemDefaultDevice()

@_cdecl("rustudio_ios_memory_breakdown")
public func rustudio_ios_memory_breakdown(
    _ outHeapUsedMb: UnsafeMutablePointer<UInt64>?,
    _ outHeapAllocMb: UnsafeMutablePointer<UInt64>?,
    _ outMetalMb: UnsafeMutablePointer<UInt64>?
) {
    var stats = malloc_statistics_t()
    malloc_zone_statistics(nil, &stats)
    outHeapUsedMb?.pointee = UInt64(stats.size_in_use) >> 20
    outHeapAllocMb?.pointee = UInt64(stats.size_allocated) >> 20
    let metalBytes = UInt64(cachedMetalDevice?.currentAllocatedSize ?? 0)
    outMetalMb?.pointee = metalBytes >> 20
}

@_cdecl("rustudio_ios_take_pending_open_url")
public func rustudio_ios_take_pending_open_url() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.takePendingOpenPath())
}

@_cdecl("rustudio_ios_file_dialog")
public func rustudio_ios_file_dialog(
    _ mode: UInt8,
    _ title: UnsafePointer<CChar>?,
    _ defaultName: UnsafePointer<CChar>?,
    _ extensionsCsv: UnsafePointer<CChar>?
) -> UnsafeMutablePointer<CChar>? {
    let t = title.map { String(cString: $0) } ?? ""
    let n = defaultName.map { String(cString: $0) } ?? ""
    let e = extensionsCsv.map { String(cString: $0) } ?? ""
    return dupCString(RustudioIosBridge.shared.runFileDialog(
        mode: mode,
        title: t,
        defaultName: n,
        extensionsCsv: e
    ))
}

@_cdecl("rustudio_ios_alert")
public func rustudio_ios_alert(
    _ title: UnsafePointer<CChar>?,
    _ body: UnsafePointer<CChar>?
) {
    let t = title.map { String(cString: $0) } ?? "Rustudio"
    let b = body.map { String(cString: $0) } ?? ""
    RustudioIosBridge.shared.presentAlert(title: t, body: b)
}

@_cdecl("rustudio_ios_fallback_fonts")
public func rustudio_ios_fallback_fonts() -> UnsafeMutablePointer<CChar>? {
    // Keep only lightweight single-face symbol/script fallbacks on iOS.
    // Loading multi-face CJK `.ttc` collections (PingFang/Hiragino/AppleSDGothicNeo)
    // and SFUI into Rust's leaked font Vec adds ~145 MiB of permanent heap at boot
    // and pushes large places into repeated Jetsam memory warnings.
    let fontNames = [
        "AppleSymbols",
        "STIXGeneral-Regular",
        "GeezaPro",
        "Thonburi",
        "DevanagariSangamMN",
        "KohinoorBangla-Regular",
        "ArialHebrew",
    ]
    let maxSingleBytes: UInt64 = 6 * 1024 * 1024
    let maxTotalBytes: UInt64 = 8 * 1024 * 1024
    var totalBytes: UInt64 = 0
    var found: [String] = []
    let fm = FileManager.default

    func tryAdd(_ path: String) {
        guard !path.isEmpty, !found.contains(path) else { return }
        let ext = URL(fileURLWithPath: path).pathExtension.lowercased()
        guard ext != "ttc" && ext != "otc" else { return }
        guard let attrs = try? fm.attributesOfItem(atPath: path),
              let size = attrs[.size] as? UInt64,
              size > 0,
              size <= maxSingleBytes,
              totalBytes + size <= maxTotalBytes
        else { return }
        totalBytes += size
        found.append(path)
    }

    for name in fontNames {
        let wanted = CTFontDescriptorCreateWithNameAndSize(name as CFString, 12.0)
        guard let matched = CTFontDescriptorCreateMatchingFontDescriptor(wanted, nil),
              let urlObj = CTFontDescriptorCopyAttribute(matched, kCTFontURLAttribute),
              let url = urlObj as? URL
        else {
            continue
        }
        tryAdd(url.path)
    }
    tryAdd("/System/Library/Fonts/Core/AppleSymbols.ttf")
    return found.isEmpty ? nil : dupCString(found.joined(separator: "\n"))
}

@_cdecl("rustudio_ios_is_ipad")
public func rustudio_ios_is_ipad() -> Bool {
    RustudioIosBridge.shared.isIpad()
}

@_cdecl("rustudio_ios_has_hardware_keyboard")
public func rustudio_ios_has_hardware_keyboard() -> Bool {
    RustudioIosBridge.shared.hasHardwareKeyboard()
}

@_cdecl("rustudio_ios_modifier_flags")
public func rustudio_ios_modifier_flags() -> UInt32 {
    RustudioIosBridge.shared.currentModifierFlags()
}

@_cdecl("rustudio_ios_pop_input_event")
public func rustudio_ios_pop_input_event() -> UnsafeMutablePointer<CChar>? {
    dupCString(RustudioIosBridge.shared.popInputEvent())
}

@_cdecl("rustudio_ios_set_mouse_callback")
public func rustudio_ios_set_mouse_callback(
    _ callback: @escaping @convention(c) (Int32, Int32, Float, Float, Float, Float) -> Void
) {
    if Thread.isMainThread {
        NativeMouse.shared.start(callback)
    } else {
        DispatchQueue.main.async { NativeMouse.shared.start(callback) }
    }
}

@_cdecl("rustudio_ios_set_mouse_lock")
public func rustudio_ios_set_mouse_lock(_ enabled: Bool) {
    if Thread.isMainThread {
        NativeMouse.shared.setLock(enabled)
    } else {
        DispatchQueue.main.async { NativeMouse.shared.setLock(enabled) }
    }
}

@_cdecl("rustudio_ios_set_input_wake_cb")
public func rustudio_ios_set_input_wake_cb(_ cb: (@convention(c) () -> Void)?) {
    RustudioIosBridge.shared.setInputWakeCallback(cb)
}

@_cdecl("rustudio_ios_set_objc_exception_cb")
public func rustudio_ios_set_objc_exception_cb(
    _ cb: (@convention(c) (UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>) -> Void)?
) {
    RustudioIosBridge.shared.setObjcExceptionCallback(cb)
}
