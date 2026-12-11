package io.github.rippelz.rustudio;

import android.app.ActivityManager;
import android.app.AlertDialog;
import android.app.NativeActivity;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageInstaller;
import android.content.res.AssetManager;
import android.database.Cursor;
import android.graphics.Insets;
import android.graphics.Rect;
import android.hardware.input.InputManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.Display;
import android.view.DisplayCutout;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CorrectionInfo;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.TextAttribute;
import android.widget.FrameLayout;
import android.widget.Toast;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

public class RustudioActivity extends NativeActivity {
    private static final String TAG = "RustudioActivity";
    private static final int REQ_FILE_DIALOG = 41001;
    private static final int REQ_FOLDER_DIALOG = 41002;
    private static final int REQ_SAVE_DIALOG = 41003;
    private static final String ACTION_INSTALL_STATUS = "io.github.rippelz.rustudio.ACTION_INSTALL_STATUS";

    private final AtomicBoolean lowMemoryFlag = new AtomicBoolean(false);
    private final AtomicBoolean inputBlurred = new AtomicBoolean(false);
    private final AtomicReference<String> pendingOpenPath = new AtomicReference<>(null);
    private final ConcurrentLinkedQueue<String> imeQueue = new ConcurrentLinkedQueue<String>() {
        @Override
        public boolean add(String e) {
            boolean ok = super.add(e);
            if (ok) {
                safeNativeImeEventsDirty();
            }
            return ok;
        }

        @Override
        public boolean offer(String e) {
            boolean ok = super.offer(e);
            if (ok) {
                safeNativeImeEventsDirty();
            }
            return ok;
        }
    };
    private boolean windowMetricsObserverInstalled = false;
    private ClipboardManager.OnPrimaryClipChangedListener clipboardListener = null;
    private final Runnable imeDropRecheckRunnable = () -> pushWindowMetricsToNative();

    private ImeBridgeView imeView = null;
    private volatile boolean imeDesired = false;
    private volatile long lastShowKeyboardUptimeMs = 0L;
    private volatile long imeDropSinceUptimeMs = 0L;
    private volatile float lastImeHeightDp = 0.0f;
    private volatile boolean isTestLoopLaunch = false;
    private volatile int testLoopScenario = 1;

    private final Object fileDialogLock = new Object();
    private CountDownLatch fileDialogLatch = null;
    private volatile String fileDialogResult = null;
    private volatile String pendingSaveDefaultName = "place.rbxl";

    // Hardware mouse pointer capture (Android API 26+ OnCapturedPointerListener)
    private static volatile boolean nativeLibLoaded = false;
    private View captureView = null;
    private boolean pointerCaptureListenerInstalled = false;
    private volatile boolean hardwareMouseActive = false;
    private volatile boolean pointerCaptured = false;
    private volatile boolean pointerCaptureDesired = false;
    private float lastUncapturedMouseX = Float.NaN;
    private float lastUncapturedMouseY = Float.NaN;
    private float lastTouchpadX = Float.NaN;
    private float lastTouchpadY = Float.NaN;
    private InputManager.InputDeviceListener inputDeviceListener = null;

    static {
        try {
            // Register librustudio_android.so with this ClassLoader so ART resolves
            // our native* JNI methods (NativeActivity's internal dlopen does not).
            System.loadLibrary("rustudio_android");
            nativeLibLoaded = true;
        } catch (UnsatisfiedLinkError e) {
            Log.w(TAG, "System.loadLibrary(rustudio_android) deferred", e);
        }
    }

    static native void nativeMouseCapture(
        int action,
        float dx,
        float dy,
        int buttonState,
        int actionButton,
        float scrollX,
        float scrollY,
        float absX,
        float absY,
        boolean isCaptured
    );
    static native void nativeHardwareMouseDetected(boolean active);
    static native void nativePointerCaptureChanged(boolean hasCapture);
    static native void nativeWindowMetrics(float l, float t, float r, float b, float imeHeightDp);
    static native void nativeInputBlurred();
    static native void nativeImeEventsDirty();
    static native void nativePendingOpenDirty();
    static native void nativeHardwareKeyboardChanged(boolean active);
    static native void nativeLowMemory();
    static native void nativeHasClipboardText(boolean hasText);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        extractBundledResources();
        handleIncomingIntent(getIntent());
        super.onCreate(savedInstanceState);
        try {
            configureWindow();
        } catch (Throwable t) {
            Log.w(TAG, "configureWindow failed", t);
        }
        installImeBridgeView();
        installCaptureView();
        installWindowMetricsObserver();
    }

    private void installCaptureView() {
        Window window = getWindow();
        View decor = window != null ? window.getDecorView() : null;
        Runnable attach = () -> {
            if (isFinishing() || isDestroyed() || captureView != null) {
                return;
            }
            try {
                captureView = new View(RustudioActivity.this);
                captureView.setBackgroundColor(0);
                captureView.setFocusable(true);
                captureView.setFocusableInTouchMode(true);
                captureView.setClickable(false);
                addContentView(captureView, new FrameLayout.LayoutParams(1, 1));
                installCapturedPointerListenerIfNeeded(captureView);
            } catch (Throwable t) {
                Log.w(TAG, "installCaptureView failed", t);
                captureView = null;
            }
        };
        if (decor != null) {
            decor.post(attach);
        } else {
            runOnUiThread(attach);
        }
    }

    private static boolean isHardwareMouseEvent(MotionEvent event) {
        if (event == null) {
            return false;
        }
        int src = event.getSource();
        if ((src & InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE) {
            return true;
        }
        if (Build.VERSION.SDK_INT >= 26
                && (src & InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE) {
            return true;
        }
        return event.getPointerCount() > 0
                && event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE;
    }

    private static boolean isRealFingerTouchEvent(MotionEvent event) {
        if (event == null || event.getPointerCount() <= 0) {
            return false;
        }
        return !isHardwareMouseEvent(event)
                && event.getToolType(0) == MotionEvent.TOOL_TYPE_FINGER;
    }

    private void safeNativeMouseCapture(
        int action,
        float dx,
        float dy,
        int buttonState,
        int actionButton,
        float scrollX,
        float scrollY,
        float absX,
        float absY,
        boolean isCaptured
    ) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeMouseCapture(action, dx, dy, buttonState, actionButton, scrollX, scrollY, absX, absY, isCaptured);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeHardwareMouseDetected(boolean active) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeHardwareMouseDetected(active);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativePointerCaptureChanged(boolean hasCapture) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativePointerCaptureChanged(hasCapture);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeWindowMetrics(float l, float t, float r, float b, float imeHeightDp) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeWindowMetrics(l, t, r, b, imeHeightDp);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeInputBlurred() {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeInputBlurred();
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeImeEventsDirty() {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeImeEventsDirty();
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativePendingOpenDirty() {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativePendingOpenDirty();
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeHardwareKeyboardChanged(boolean active) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeHardwareKeyboardChanged(active);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeLowMemory() {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeLowMemory();
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private void safeNativeHasClipboardText(boolean hasText) {
        if (!nativeLibLoaded) {
            return;
        }
        try {
            nativeHasClipboardText(hasText);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private boolean hasClipboardTextOnUiThread() {
        try {
            ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm == null || !cm.hasPrimaryClip()) {
                return false;
            }
            ClipDescription desc = cm.getPrimaryClipDescription();
            if (desc == null) {
                return true;
            }
            return desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN)
                || desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)
                || desc.hasMimeType("text/*");
        } catch (Throwable ignored) {
            return false;
        }
    }

    private void pushClipboardHasTextToNative() {
        safeNativeHasClipboardText(hasClipboardTextOnUiThread());
    }

    private void pushWindowMetricsToNative() {
        pushWindowMetricsToNative(null);
    }

    private void pushWindowMetricsToNative(WindowInsets providedInsets) {
        try {
            float[] insets = extractSafeInsetsDp(providedInsets);
            float imeH = getImeHeightDp();
            safeNativeWindowMetrics(insets[0], insets[1], insets[2], insets[3], imeH);
        } catch (Throwable ignored) {
        }
    }

    private void installWindowMetricsObserver() {
        Window window = getWindow();
        View decor = window != null ? window.getDecorView() : null;
        Runnable install = () -> {
            if (isFinishing() || isDestroyed() || windowMetricsObserverInstalled) {
                return;
            }
            Window w = getWindow();
            View d = w != null ? w.getDecorView() : null;
            if (d == null) {
                return;
            }
            windowMetricsObserverInstalled = true;
            d.setOnApplyWindowInsetsListener((v, insets) -> {
                WindowInsets applied = v.onApplyWindowInsets(insets);
                pushWindowMetricsToNative(applied != null ? applied : insets);
                return applied;
            });
            d.getViewTreeObserver().addOnGlobalLayoutListener(this::pushWindowMetricsToNative);
            d.requestApplyInsets();
            pushWindowMetricsToNative();
            safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
            if (clipboardListener == null) {
                try {
                    ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                    if (cm != null) {
                        clipboardListener = this::pushClipboardHasTextToNative;
                        cm.addPrimaryClipChangedListener(clipboardListener);
                    }
                } catch (Throwable ignored) {
                }
            }
            pushClipboardHasTextToNative();
        };
        if (decor != null) {
            decor.post(install);
        } else {
            runOnUiThread(install);
        }
    }

    private void installCapturedPointerListenerIfNeeded(View target) {
        if (Build.VERSION.SDK_INT < 26 || target == null || pointerCaptureListenerInstalled) {
            return;
        }
        pointerCaptureListenerInstalled = true;
        target.setOnCapturedPointerListener((view, event) -> {
            if (event == null) {
                return false;
            }
            int action = event.getActionMasked();
            int source = event.getSource();
            boolean isRelative = (source & InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE;
            boolean isMouse = isRelative || (source & InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE;
            boolean isTouchpad = !isMouse && ((source & InputDevice.SOURCE_TOUCHPAD) == InputDevice.SOURCE_TOUCHPAD);
            float dx = 0.0f;
            float dy = 0.0f;
            if (isMouse) {
                if (action == MotionEvent.ACTION_MOVE || action == MotionEvent.ACTION_HOVER_MOVE) {
                    if (isRelative) {
                        dx = event.getX();
                        dy = event.getY();
                        int history = event.getHistorySize();
                        for (int i = 0; i < history; i++) {
                            dx += event.getHistoricalX(i);
                            dy += event.getHistoricalY(i);
                        }
                    }
                    if (dx == 0.0f && dy == 0.0f) {
                        dx = event.getAxisValue(MotionEvent.AXIS_RELATIVE_X);
                        dy = event.getAxisValue(MotionEvent.AXIS_RELATIVE_Y);
                        int history = event.getHistorySize();
                        for (int i = 0; i < history; i++) {
                            dx += event.getHistoricalAxisValue(MotionEvent.AXIS_RELATIVE_X, i);
                            dy += event.getHistoricalAxisValue(MotionEvent.AXIS_RELATIVE_Y, i);
                        }
                    }
                }
            } else if (isTouchpad) {
                if (action == MotionEvent.ACTION_DOWN) {
                    lastTouchpadX = event.getX();
                    lastTouchpadY = event.getY();
                } else if (action == MotionEvent.ACTION_MOVE) {
                    float x = event.getX();
                    float y = event.getY();
                    if (!Float.isNaN(lastTouchpadX) && !Float.isNaN(lastTouchpadY)) {
                        dx = x - lastTouchpadX;
                        dy = y - lastTouchpadY;
                    }
                    lastTouchpadX = x;
                    lastTouchpadY = y;
                } else if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                    lastTouchpadX = Float.NaN;
                    lastTouchpadY = Float.NaN;
                }
            }
            float scrollX = 0.0f;
            float scrollY = 0.0f;
            if (action == MotionEvent.ACTION_SCROLL) {
                scrollX = event.getAxisValue(MotionEvent.AXIS_HSCROLL);
                scrollY = event.getAxisValue(MotionEvent.AXIS_VSCROLL);
                int history = event.getHistorySize();
                for (int i = 0; i < history; i++) {
                    scrollX += event.getHistoricalAxisValue(MotionEvent.AXIS_HSCROLL, i);
                    scrollY += event.getHistoricalAxisValue(MotionEvent.AXIS_VSCROLL, i);
                }
            }
            int buttonState = event.getButtonState();
            int actionButton = event.getActionButton();
            safeNativeMouseCapture(action, dx, dy, buttonState, actionButton, scrollX, scrollY, -1.0f, -1.0f, true);
            return true;
        });
    }

    private void forwardUncapturedMouseEvent(MotionEvent event) {
        if (event == null) {
            return;
        }
        int action = event.getActionMasked();
        float absX = event.getX();
        float absY = event.getY();
        float dx = 0.0f;
        float dy = 0.0f;
        if (action == MotionEvent.ACTION_HOVER_ENTER
                || action == MotionEvent.ACTION_HOVER_EXIT
                || action == MotionEvent.ACTION_CANCEL) {
            lastUncapturedMouseX = Float.NaN;
            lastUncapturedMouseY = Float.NaN;
        } else if (action != MotionEvent.ACTION_SCROLL) {
            dx = Float.isNaN(lastUncapturedMouseX) ? 0.0f : (absX - lastUncapturedMouseX);
            dy = Float.isNaN(lastUncapturedMouseY) ? 0.0f : (absY - lastUncapturedMouseY);
            lastUncapturedMouseX = absX;
            lastUncapturedMouseY = absY;
        }
        float scrollX = event.getAxisValue(MotionEvent.AXIS_HSCROLL);
        float scrollY = event.getAxisValue(MotionEvent.AXIS_VSCROLL);
        int buttonState = event.getButtonState();
        int actionButton = (Build.VERSION.SDK_INT >= 23) ? event.getActionButton() : 0;
        safeNativeMouseCapture(action, dx, dy, buttonState, actionButton, scrollX, scrollY, absX, absY, false);
    }

    private boolean hasAnyPhysicalHardwareMouse() {
        try {
            int[] ids = InputDevice.getDeviceIds();
            if (ids == null) {
                return false;
            }
            for (int id : ids) {
                InputDevice dev = InputDevice.getDevice(id);
                if (dev == null || dev.isVirtual()) {
                    continue;
                }
                int src = dev.getSources();
                if ((src & InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE
                        || (Build.VERSION.SDK_INT >= 26
                                && (src & InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE)) {
                    return true;
                }
            }
        } catch (Throwable ignored) {
        }
        return false;
    }

    private void registerInputDeviceListener() {
        if (inputDeviceListener != null) {
            return;
        }
        try {
            InputManager inputManager = (InputManager) getSystemService(Context.INPUT_SERVICE);
            if (inputManager == null) {
                return;
            }
            inputDeviceListener = new InputManager.InputDeviceListener() {
                @Override
                public void onInputDeviceAdded(int deviceId) {
                    safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
                }

                @Override
                public void onInputDeviceRemoved(int deviceId) {
                    if (hardwareMouseActive && !hasAnyPhysicalHardwareMouse()) {
                        releaseHardwareMouseCapture(true);
                    }
                    safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
                }

                @Override
                public void onInputDeviceChanged(int deviceId) {
                    if (hardwareMouseActive && !hasAnyPhysicalHardwareMouse()) {
                        releaseHardwareMouseCapture(true);
                    }
                    safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
                }
            };
            inputManager.registerInputDeviceListener(inputDeviceListener, new Handler(Looper.getMainLooper()));
        } catch (Throwable ignored) {
        }
    }

    private void noteHardwareMouseActive() {
        if (!hardwareMouseActive) {
            hardwareMouseActive = true;
            safeNativeHardwareMouseDetected(true);
        }
        registerInputDeviceListener();
    }

    private void activateHardwareMouseCapture() {
        if (!hardwareMouseActive) {
            pointerCaptureDesired = false;
            return;
        }
        if (Build.VERSION.SDK_INT < 26 || captureView == null || imeDesired) {
            return;
        }
        installCapturedPointerListenerIfNeeded(captureView);
        if (hasWindowFocus() && !captureView.hasPointerCapture()) {
            try {
                if (!captureView.hasFocus()) {
                    captureView.requestFocus();
                }
                captureView.requestPointerCapture();
            } catch (Throwable ignored) {
            }
        }
    }

    private void releaseHardwareMouseCapture(boolean deactivateMouse) {
        lastUncapturedMouseX = Float.NaN;
        lastUncapturedMouseY = Float.NaN;
        lastTouchpadX = Float.NaN;
        lastTouchpadY = Float.NaN;
        if (Build.VERSION.SDK_INT >= 26 && captureView != null && captureView.hasPointerCapture()) {
            try {
                captureView.releasePointerCapture();
            } catch (Throwable ignored) {
            }
        }
        if (deactivateMouse) {
            pointerCaptureDesired = false;
            if (hardwareMouseActive) {
                hardwareMouseActive = false;
                safeNativeHardwareMouseDetected(false);
            }
        }
    }

    /** Called from Rust JNI (`android_ffi::set_pointer_capture`) to request or release capture. */
    public void setPointerCapture(final boolean capture) {
        if (Build.VERSION.SDK_INT < 26) {
            return;
        }
        runOnUiThread(() -> {
            if (capture) {
                if (!hardwareMouseActive) {
                    pointerCaptureDesired = false;
                    return;
                }
                pointerCaptureDesired = true;
                activateHardwareMouseCapture();
            } else {
                pointerCaptureDesired = false;
                releaseHardwareMouseCapture(false);
            }
        });
    }

    @Override
    public void onPointerCaptureChanged(boolean hasCapture) {
        super.onPointerCaptureChanged(hasCapture);
        pointerCaptured = hasCapture;
        lastUncapturedMouseX = Float.NaN;
        lastUncapturedMouseY = Float.NaN;
        lastTouchpadX = Float.NaN;
        lastTouchpadY = Float.NaN;
        safeNativePointerCaptureChanged(hasCapture);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent ev) {
        if (isHardwareMouseEvent(ev)) {
            noteHardwareMouseActive();
            boolean captured = Build.VERSION.SDK_INT >= 26
                    && captureView != null
                    && captureView.hasPointerCapture();
            if (captured) {
                return true;
            }
        }
        return super.dispatchGenericMotionEvent(ev);
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent ev) {
        if (isHardwareMouseEvent(ev)) {
            noteHardwareMouseActive();
            boolean captured = Build.VERSION.SDK_INT >= 26
                    && captureView != null
                    && captureView.hasPointerCapture();
            if (captured) {
                return true;
            }
        } else if ((hardwareMouseActive || pointerCaptured) && isRealFingerTouchEvent(ev)) {
            releaseHardwareMouseCapture(true);
        }
        return super.dispatchTouchEvent(ev);
    }

    private void installImeBridgeView() {
        Window window = getWindow();
        View decor = window != null ? window.getDecorView() : null;
        Runnable attach = () -> {
            if (isFinishing() || isDestroyed() || imeView != null) {
                return;
            }
            try {
                imeView = new ImeBridgeView(RustudioActivity.this, imeQueue);
                ViewGroup.LayoutParams lp = new ViewGroup.LayoutParams(1, 1);
                addContentView(imeView, lp);
            } catch (Throwable t) {
                Log.e(TAG, "installImeBridgeView failed", t);
                imeView = null;
            }
        };
        if (decor != null) {
            decor.post(attach);
        } else {
            runOnUiThread(attach);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIncomingIntent(intent);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (!isTestLoopLaunch) {
            startKeepAliveService();
        }
    }

    @Override
    protected void onDestroy() {
        stopKeepAliveService();
        // winit 0.30 ignores Android's MainEvent::Destroy, so calling
        // NativeActivity's super.onDestroy() deadlocks the UI thread forever in
        // android-activity's notify_destroyed() waiting for android_main to
        // stop. Reopening the app then attaches to the deadlocked process and
        // shows a permanent black screen. All config changes are declared in
        // AndroidManifest.xml (configChanges), so onDestroy only runs on real
        // Activity teardown — terminate the process cleanly so the next launch
        // always starts fresh.
        android.os.Process.killProcess(android.os.Process.myPid());
        System.exit(0);
    }

    private void startKeepAliveService() {
        if (KeepAliveService.isRunning()) {
            return;
        }
        try {
            Intent svc = new Intent(this, KeepAliveService.class);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(svc);
            } else {
                startService(svc);
            }
        } catch (Throwable t) {
            // Android 12+ may refuse FGS start if the Activity was already backgrounded
            // mid-transition; never crash the editor over keep-alive setup.
            Log.w(TAG, "startKeepAliveService skipped", t);
        }
    }

    private void stopKeepAliveService() {
        try {
            stopService(new Intent(this, KeepAliveService.class));
        } catch (Throwable ignored) {
        }
    }

    public boolean isKeepAliveRunning() {
        return KeepAliveService.isRunning();
    }

    @Override
    protected void onPause() {
        releaseHardwareMouseCapture(false);
        super.onPause();
    }

    @Override
    public void onConfigurationChanged(android.content.res.Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
        pushWindowMetricsToNative();
        Window w = getWindow();
        View d = w != null ? w.getDecorView() : null;
        if (d != null) {
            d.requestApplyInsets();
            d.post(this::pushWindowMetricsToNative);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            applyPreferredRefreshRate();
            if (!imeDesired && lastImeHeightDp <= 10.0f) {
                applyImmersiveMode();
            }
            if (!imeDesired && pointerCaptureDesired) {
                activateHardwareMouseCapture();
            }
            pushWindowMetricsToNative();
            safeNativeHardwareKeyboardChanged(hasHardwareKeyboard());
            pushClipboardHasTextToNative();
        } else {
            releaseHardwareMouseCapture(false);
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        // Ignore TRIM_MEMORY_UI_HIDDEN (20) and TRIM_MEMORY_BACKGROUND (40), which
        // fire on every normal app switch even when plenty of RAM is free.
        if (level == TRIM_MEMORY_RUNNING_CRITICAL || level >= TRIM_MEMORY_COMPLETE) {
            lowMemoryFlag.set(true);
            safeNativeLowMemory();
        } else if (level == TRIM_MEMORY_RUNNING_LOW || level == TRIM_MEMORY_MODERATE) {
            ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
            if (am != null) {
                ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
                am.getMemoryInfo(mi);
                long threshold = (level == TRIM_MEMORY_MODERATE)
                    ? 384L * 1024L * 1024L
                    : 512L * 1024L * 1024L;
                if (mi.lowMemory || mi.availMem < threshold) {
                    lowMemoryFlag.set(true);
                    safeNativeLowMemory();
                }
            }
        }
    }

    @Override
    public void onLowMemory() {
        super.onLowMemory();
        lowMemoryFlag.set(true);
        safeNativeLowMemory();
    }

    private void configureWindow() {
        Window window = getWindow();
        if (window == null) {
            return;
        }
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            WindowManager.LayoutParams lp = window.getAttributes();
            lp.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(lp);
        }
        applyPreferredRefreshRate();
        applyImmersiveMode();
    }

    @SuppressWarnings("deprecation")
    private void applyPreferredRefreshRate() {
        Window window = getWindow();
        if (window == null) {
            return;
        }
        try {
            Display display = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)
                ? getDisplay()
                : getWindowManager().getDefaultDisplay();
            if (display == null) {
                return;
            }
            Display.Mode current = display.getMode();
            Display.Mode[] modes = display.getSupportedModes();
            if (current == null || modes == null || modes.length == 0) {
                return;
            }
            Display.Mode best = current;
            for (Display.Mode m : modes) {
                if (m.getPhysicalWidth() == current.getPhysicalWidth()
                        && m.getPhysicalHeight() == current.getPhysicalHeight()
                        && m.getRefreshRate() > best.getRefreshRate() + 0.5f) {
                    best = m;
                }
            }
            WindowManager.LayoutParams lp = window.getAttributes();
            boolean changed = false;
            if (lp.preferredDisplayModeId != best.getModeId()) {
                lp.preferredDisplayModeId = best.getModeId();
                changed = true;
            }
            if (best.getRefreshRate() > 60.5f && Math.abs(lp.preferredRefreshRate - best.getRefreshRate()) > 0.5f) {
                lp.preferredRefreshRate = best.getRefreshRate();
                changed = true;
            }
            if (changed) {
                window.setAttributes(lp);
                Log.i(TAG, "Requested display mode " + best.getModeId() + " (" + best.getRefreshRate() + " Hz)");
            }
        } catch (Throwable t) {
            Log.w(TAG, "applyPreferredRefreshRate failed", t);
        }
    }

    @SuppressWarnings("deprecation")
    private void applyImmersiveMode() {
        Window window = getWindow();
        if (window == null) {
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.setDecorFitsSystemWindows(false);
            WindowInsetsController controller = window.getInsetsController();
            if (controller != null) {
                controller.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
                controller.setSystemBarsBehavior(
                    WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                );
            }
        } else {
            View decor = window.getDecorView();
            if (decor != null) {
                decor.setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_FULLSCREEN
                );
            }
        }
    }

    private void handleIncomingIntent(Intent intent) {
        if (intent == null) {
            return;
        }
        String action = intent.getAction();
        if (ACTION_INSTALL_STATUS.equals(action)) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                @SuppressWarnings("deprecation")
                Intent confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT);
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    try {
                        startActivity(confirm);
                    } catch (Exception e) {
                        Log.e(TAG, "Failed to launch PackageInstaller confirmation", e);
                    }
                }
            } else if (status == PackageInstaller.STATUS_SUCCESS) {
                Log.i(TAG, "APK update installed successfully");
            } else {
                String msg = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
                Log.w(TAG, "APK install status=" + status + " msg=" + msg);
            }
            return;
        }
        if ("com.google.intent.action.TEST_LOOP".equals(action)) {
            isTestLoopLaunch = true;
            testLoopScenario = intent.getIntExtra("scenario", 1);
            Log.i(TAG, "Firebase Test Lab Game Loop launch detected (scenario=" + testLoopScenario + ")");
            return;
        }
        if (Intent.ACTION_VIEW.equals(action) && intent.getData() != null) {
            String copied = copyUriToImports(intent.getData());
            if (copied != null) {
                pendingOpenPath.set(copied);
                safeNativePendingOpenDirty();
            }
        }
    }

    private void extractBundledResources() {
        File outRoot = new File(getFilesDir(), "resources");
        File stampFile = new File(outRoot, ".version");
        String currentVersion = getAppVersionStamp();
        if (stampFile.isFile()) {
            try {
                byte[] existing = readAllBytes(stampFile);
                if (currentVersion.equals(new String(existing, StandardCharsets.UTF_8).trim())) {
                    return;
                }
            } catch (IOException ignored) {
            }
        }
        try {
            AssetManager assets = getAssets();
            copyAssetTree(assets, "resources", outRoot);
            if (!outRoot.exists()) {
                outRoot.mkdirs();
            }
            try (FileOutputStream fos = new FileOutputStream(stampFile)) {
                fos.write(currentVersion.getBytes(StandardCharsets.UTF_8));
            }
        } catch (IOException e) {
            Log.e(TAG, "Failed extracting bundled resources", e);
        }
    }

    private String getAppVersionStamp() {
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(getPackageName(), 0);
            return pi.versionName + ":" + pi.lastUpdateTime;
        } catch (Exception e) {
            return "dev";
        }
    }

    private static byte[] readAllBytes(File f) throws IOException {
        try (InputStream in = new java.io.FileInputStream(f)) {
            byte[] buf = new byte[(int) Math.min(f.length(), 4096)];
            int n = in.read(buf);
            if (n <= 0) {
                return new byte[0];
            }
            byte[] out = new byte[n];
            System.arraycopy(buf, 0, out, 0, n);
            return out;
        }
    }

    private static void copyAssetTree(AssetManager assets, String assetPath, File dst) throws IOException {
        String[] entries = assets.list(assetPath);
        if (entries == null || entries.length == 0) {
            File parent = dst.getParentFile();
            if (parent != null && !parent.exists()) {
                parent.mkdirs();
            }
            try (InputStream in = assets.open(assetPath);
                 OutputStream out = new FileOutputStream(dst)) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
            }
        } else {
            if (!dst.exists()) {
                dst.mkdirs();
            }
            for (String child : entries) {
                copyAssetTree(assets, assetPath + "/" + child, new File(dst, child));
            }
        }
    }

    // -------------------------------------------------------------------------
    // JNI-callable bridge methods (see crates/rustudio-core/src/android_ffi.rs)
    // -------------------------------------------------------------------------

    public float[] getSafeInsetsDp() {
        return extractSafeInsetsDp(null);
    }

    @SuppressWarnings("deprecation")
    private float[] extractSafeInsetsDp(WindowInsets providedInsets) {
        float density = getResources().getDisplayMetrics().density;
        if (density <= 0.0f) {
            density = 1.0f;
        }
        float l = 0f, t = 0f, r = 0f, b = 0f;
        WindowInsets insets = providedInsets;
        if (insets == null) {
            View decor = getWindow() != null ? getWindow().getDecorView() : null;
            if (decor != null) {
                insets = decor.getRootWindowInsets();
            }
        }
        if (insets == null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                WindowManager wm = getWindowManager();
                if (wm != null) {
                    insets = wm.getCurrentWindowMetrics().getWindowInsets();
                }
            } catch (Throwable ignored) {
            }
        }
        if (insets != null) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                Insets cut = insets.getInsets(WindowInsets.Type.displayCutout());
                l = Math.max(l, cut.left);
                t = Math.max(t, cut.top);
                r = Math.max(r, cut.right);
                b = Math.max(b, cut.bottom);
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                DisplayCutout cutout = insets.getDisplayCutout();
                if (cutout != null) {
                    l = Math.max(l, cutout.getSafeInsetLeft());
                    t = Math.max(t, cutout.getSafeInsetTop());
                    r = Math.max(r, cutout.getSafeInsetRight());
                    b = Math.max(b, cutout.getSafeInsetBottom());
                }
            }
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && !isInMultiWindowMode()) {
            try {
                Display display = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)
                    ? getDisplay()
                    : (getWindowManager() != null ? getWindowManager().getDefaultDisplay() : null);
                DisplayCutout cutout = display != null ? display.getCutout() : null;
                if (cutout != null) {
                    l = Math.max(l, cutout.getSafeInsetLeft());
                    t = Math.max(t, cutout.getSafeInsetTop());
                    r = Math.max(r, cutout.getSafeInsetRight());
                    b = Math.max(b, cutout.getSafeInsetBottom());
                }
            } catch (Throwable ignored) {
            }
        }
        return new float[] { l / density, t / density, r / density, b / density };
    }

    public float getImeHeightDp() {
        float density = getResources().getDisplayMetrics().density;
        if (density <= 0.0f) {
            density = 1.0f;
        }
        float heightDp = 0.0f;
        boolean measured = false;
        View decor = getWindow() != null ? getWindow().getDecorView() : null;
        if (decor != null) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                WindowInsets insets = decor.getRootWindowInsets();
                if (insets != null) {
                    Insets ime = insets.getInsets(WindowInsets.Type.ime());
                    heightDp = Math.max(0, ime.bottom) / density;
                    measured = true;
                }
            } else {
                Rect r = new Rect();
                decor.getWindowVisibleDisplayFrame(r);
                int screenH = decor.getRootView().getHeight();
                if (screenH > 0) {
                    int keypad = screenH - r.bottom;
                    if (keypad > screenH * 0.15) {
                        heightDp = keypad / density;
                    }
                    measured = true;
                }
            }
        }
        if (!measured) {
            // Transient null WindowInsets from the render thread must never read as
            // 0dp and falsely trigger external keyboard dismissal.
            return lastImeHeightDp;
        }
        long nowMs = android.os.SystemClock.uptimeMillis();
        if (lastImeHeightDp > 40.0f && heightDp <= 10.0f) {
            if (imeDesired) {
                long dropSince = imeDropSinceUptimeMs;
                if (dropSince == 0L) {
                    imeDropSinceUptimeMs = nowMs;
                    if (decor != null) {
                        decor.removeCallbacks(imeDropRecheckRunnable);
                        decor.postDelayed(imeDropRecheckRunnable, 130L);
                    }
                    return lastImeHeightDp;
                }
                if (nowMs - dropSince < 120L) {
                    return lastImeHeightDp;
                }
                long sinceShowMs = nowMs - lastShowKeyboardUptimeMs;
                if (sinceShowMs > 450L) {
                    inputBlurred.set(true);
                    safeNativeInputBlurred();
                    imeDesired = false;
                    runOnUiThread(() -> {
                        if (imeView != null && !imeDesired) {
                            imeView.setImeActive(false);
                        }
                    });
                }
            }
            imeDropSinceUptimeMs = 0L;
        } else {
            imeDropSinceUptimeMs = 0L;
        }
        lastImeHeightDp = heightDp;
        return heightDp;
    }

    public boolean takeInputBlurred() {
        return inputBlurred.getAndSet(false);
    }

    public String takeImeEvents() {
        if (imeQueue.isEmpty()) {
            return "";
        }
        StringBuilder sb = new StringBuilder();
        String item;
        while ((item = imeQueue.poll()) != null) {
            if (sb.length() > 0) {
                sb.append('\u001E');
            }
            sb.append(item);
        }
        return sb.toString();
    }

    public void showKeyboard() {
        imeDesired = true;
        lastShowKeyboardUptimeMs = android.os.SystemClock.uptimeMillis();
        imeDropSinceUptimeMs = 0L;
        inputBlurred.set(false);
        runOnUiThread(() -> {
            if (!imeDesired) {
                return;
            }
            InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm == null) {
                return;
            }
            releaseHardwareMouseCapture(false);
            if (captureView != null) {
                captureView.setFocusable(false);
                captureView.setFocusableInTouchMode(false);
            }
            if (imeView == null) {
                View decor = getWindow() != null ? getWindow().getDecorView() : null;
                if (decor != null) {
                    decor.setFocusableInTouchMode(true);
                    decor.requestFocus();
                    imm.showSoftInput(decor, InputMethodManager.SHOW_IMPLICIT);
                }
                return;
            }
            if (imeView.hasFocus() && lastImeHeightDp > 40.0f) {
                // Focus moved to a different text field (or a field was cleared)
                // while the soft keyboard stayed open: drop any stale composing
                // span and restart the IME input session so the next commit
                // cannot backspace into the newly focused field.
                imeView.resetComposition();
                imm.restartInput(imeView);
                return;
            }
            imeView.setImeActive(true);
            imeView.resetComposition();
            imeView.requestFocus();
            if (!imm.showSoftInput(imeView, 0)) {
                imeView.postDelayed(() -> {
                    if (imeDesired && imeView != null) {
                        imeView.setImeActive(true);
                        imeView.requestFocus();
                        imm.showSoftInput(imeView, 0);
                    }
                }, 80);
            }
        });
    }

    public void resetImeComposition() {
        runOnUiThread(() -> {
            if (!imeDesired || imeView == null) {
                return;
            }
            InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
            imeView.resetComposition();
            if (imm != null && imeView.hasFocus()) {
                imm.restartInput(imeView);
            }
        });
    }

    public void hideKeyboard() {
        imeDesired = false;
        imeDropSinceUptimeMs = 0L;
        inputBlurred.set(false);
        runOnUiThread(() -> {
            if (imeDesired) {
                return;
            }
            InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
            View target = imeView != null ? imeView : (getWindow() != null ? getWindow().getDecorView() : null);
            if (imm != null && target != null && target.getWindowToken() != null) {
                imm.hideSoftInputFromWindow(target.getWindowToken(), 0);
            }
            if (imeView != null) {
                imeView.setImeActive(false);
            }
            if (captureView != null) {
                captureView.setFocusable(true);
                captureView.setFocusableInTouchMode(true);
            }
            if (pointerCaptureDesired) {
                activateHardwareMouseCapture();
            }
            if (target != null) {
                target.postDelayed(() -> {
                    if (!imeDesired) {
                        applyImmersiveMode();
                    }
                }, 220);
            }
        });
    }

    private static final class ImeBridgeView extends View {
        private final ConcurrentLinkedQueue<String> queue;
        private final android.text.Editable editable =
            android.text.Editable.Factory.getInstance().newEditable("");
        private String lastSynced = "";
        private int batchDepth = 0;
        private int pendingExtraBefore = 0;
        private int pendingExtraAfter = 0;

        ImeBridgeView(Context context, ConcurrentLinkedQueue<String> queue) {
            super(context);
            this.queue = queue;
            // Start non-focusable so hardware keyboards (e.g. Chromebooks / Bluetooth
            // keyboards) route WASD/shortcuts straight to NativeActivity when no text
            // input is active.
            setFocusable(false);
            setFocusableInTouchMode(false);
            setClickable(false);
            setLongClickable(false);
            setAlpha(0.0f);
        }

        void setImeActive(boolean active) {
            setFocusable(active);
            setFocusableInTouchMode(active);
            if (!active) {
                resetComposition();
                if (hasFocus()) {
                    clearFocus();
                }
            }
        }

        void resetComposition() {
            editable.clear();
            android.text.Selection.setSelection(editable, 0);
            lastSynced = "";
            batchDepth = 0;
            pendingExtraBefore = 0;
            pendingExtraAfter = 0;
        }

        private void emitText(CharSequence text) {
            if (text == null || text.length() == 0) {
                return;
            }
            String s = text.toString().replace("\r\n", "\n").replace('\r', '\n');
            int start = 0;
            int nl;
            while ((nl = s.indexOf('\n', start)) >= 0) {
                if (nl > start) {
                    queue.add("T:" + s.substring(start, nl));
                }
                queue.add("E");
                start = nl + 1;
            }
            if (start < s.length()) {
                queue.add("T:" + s.substring(start));
            }
        }

        private void emitForwardDeletes(int count) {
            int n = Math.min(Math.max(count, 0), 64);
            for (int i = 0; i < n; i++) {
                queue.add("K:del");
            }
        }

        private void syncIfNotBatch() {
            if (batchDepth <= 0) {
                syncEditableDiff();
                flushPendingExtraDeletes();
            }
        }

        private void flushPendingExtraDeletes() {
            if (pendingExtraBefore > 0) {
                queue.add("B:" + Math.min(pendingExtraBefore, 64));
                pendingExtraBefore = 0;
            }
            if (pendingExtraAfter > 0) {
                emitForwardDeletes(pendingExtraAfter);
                pendingExtraAfter = 0;
            }
        }

        private void syncEditableDiff() {
            String cur = editable.toString();
            String prev = lastSynced;
            if (cur.equals(prev)) {
                maybeTrimEditable();
                return;
            }
            int minLen = Math.min(prev.length(), cur.length());
            int prefix = 0;
            while (prefix < minLen && prev.charAt(prefix) == cur.charAt(prefix)) {
                prefix++;
            }
            // Never split a UTF-16 surrogate pair at the common-prefix boundary.
            if (prefix > 0 && prefix < minLen
                    && Character.isHighSurrogate(prev.charAt(prefix - 1))) {
                prefix--;
            }
            int delCp = prefix < prev.length() ? prev.codePointCount(prefix, prev.length()) : 0;
            String ins = prefix < cur.length() ? cur.substring(prefix) : "";
            if (delCp > 0) {
                queue.add("B:" + Math.min(delCp, 64));
            }
            if (!ins.isEmpty()) {
                emitText(ins);
            }
            if (cur.indexOf('\n') >= 0 || cur.indexOf('\r') >= 0) {
                editable.clear();
                android.text.Selection.setSelection(editable, 0);
                lastSynced = "";
            } else {
                lastSynced = cur;
                maybeTrimEditable();
            }
        }

        private void maybeTrimEditable() {
            if (batchDepth > 0 || editable.length() <= 160) {
                return;
            }
            if (BaseInputConnection.getComposingSpanStart(editable) >= 0) {
                return;
            }
            int drop = editable.length() - 64;
            if (drop > 0 && Character.isLowSurrogate(editable.charAt(drop))
                    && Character.isHighSurrogate(editable.charAt(drop - 1))) {
                drop--;
            }
            if (drop > 0) {
                int selStart = android.text.Selection.getSelectionStart(editable);
                int selEnd = android.text.Selection.getSelectionEnd(editable);
                if (selStart < 0) {
                    selStart = editable.length();
                }
                if (selEnd < 0) {
                    selEnd = editable.length();
                }
                editable.delete(0, drop);
                android.text.Selection.setSelection(
                    editable,
                    Math.max(0, Math.min(selStart - drop, editable.length())),
                    Math.max(0, Math.min(selEnd - drop, editable.length()))
                );
                lastSynced = editable.toString();
            }
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return isFocusable();
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
            if (!isFocusable()) {
                return null;
            }
            // TYPE_TEXT_VARIATION_VISIBLE_PASSWORD is required alongside
            // TYPE_TEXT_FLAG_NO_SUGGESTIONS to stop Samsung Keyboard / Gboard
            // from auto-correcting or auto-spacing after `.` + uppercase (e.g.
            // `game.R` -> `game R`, `Replicated.` -> `Replica `).
            outAttrs.inputType = EditorInfo.TYPE_CLASS_TEXT
                | EditorInfo.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                | EditorInfo.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD;
            outAttrs.imeOptions = EditorInfo.IME_ACTION_DONE
                | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                | EditorInfo.IME_FLAG_NO_FULLSCREEN;
            resetComposition();
            outAttrs.initialSelStart = 0;
            outAttrs.initialSelEnd = 0;
            // Full-editor BaseInputConnection backed by a real Editable so Gboard /
            // OEM keyboards can query getTextBeforeCursor() and call
            // setComposingRegion() / finishComposingText() without losing the active
            // composing span and duplicating every keystroke (e.g. "f" -> "ffi" -> "ffifix").
            return new BaseInputConnection(this, true) {
                @Override
                public android.text.Editable getEditable() {
                    return editable;
                }

                @Override
                public boolean beginBatchEdit() {
                    batchDepth++;
                    return super.beginBatchEdit();
                }

                @Override
                public boolean endBatchEdit() {
                    boolean r = super.endBatchEdit();
                    if (batchDepth > 0) {
                        batchDepth--;
                    }
                    if (batchDepth == 0) {
                        syncEditableDiff();
                        flushPendingExtraDeletes();
                    }
                    return r;
                }

                @Override
                public boolean commitText(CharSequence text, int newCursorPosition) {
                    boolean ok = super.commitText(text, newCursorPosition);
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean setComposingText(CharSequence text, int newCursorPosition) {
                    boolean ok = super.setComposingText(text, newCursorPosition);
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean setComposingRegion(int start, int end) {
                    boolean ok = super.setComposingRegion(start, end);
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean finishComposingText() {
                    boolean ok = super.finishComposingText();
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean commitCorrection(CorrectionInfo correctionInfo) {
                    return true;
                }

                @Override
                public boolean deleteSurroundingText(int beforeLength, int afterLength) {
                    int selStart = android.text.Selection.getSelectionStart(editable);
                    int selEnd = android.text.Selection.getSelectionEnd(editable);
                    if (selStart < 0) {
                        selStart = editable.length();
                    }
                    if (selEnd < 0) {
                        selEnd = editable.length();
                    }
                    int lo = Math.min(selStart, selEnd);
                    int hi = Math.max(selStart, selEnd);
                    int extraBefore = Math.max(0, beforeLength - lo);
                    int extraAfter = Math.max(0, afterLength - (editable.length() - hi));
                    boolean ok = super.deleteSurroundingText(beforeLength, afterLength);
                    if (extraBefore > 0) {
                        pendingExtraBefore = Math.min(pendingExtraBefore + extraBefore, 64);
                    }
                    if (extraAfter > 0) {
                        pendingExtraAfter = Math.min(pendingExtraAfter + extraAfter, 64);
                    }
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
                    int selStart = android.text.Selection.getSelectionStart(editable);
                    int selEnd = android.text.Selection.getSelectionEnd(editable);
                    if (selStart < 0) {
                        selStart = editable.length();
                    }
                    if (selEnd < 0) {
                        selEnd = editable.length();
                    }
                    int lo = Math.min(selStart, selEnd);
                    int hi = Math.max(selStart, selEnd);
                    String s = editable.toString();
                    int beforeCpAvail = s.codePointCount(0, lo);
                    int afterCpAvail = s.codePointCount(hi, s.length());
                    int extraBefore = Math.max(0, beforeLength - beforeCpAvail);
                    int extraAfter = Math.max(0, afterLength - afterCpAvail);
                    boolean ok = super.deleteSurroundingTextInCodePoints(beforeLength, afterLength);
                    if (extraBefore > 0) {
                        pendingExtraBefore = Math.min(pendingExtraBefore + extraBefore, 64);
                    }
                    if (extraAfter > 0) {
                        pendingExtraAfter = Math.min(pendingExtraAfter + extraAfter, 64);
                    }
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean replaceText(
                        int start,
                        int end,
                        CharSequence text,
                        int newCursorPosition,
                        TextAttribute textAttribute) {
                    boolean ok = super.replaceText(start, end, text, newCursorPosition, textAttribute);
                    syncIfNotBatch();
                    return ok;
                }

                @Override
                public boolean performEditorAction(int actionCode) {
                    syncEditableDiff();
                    resetComposition();
                    queue.add("E");
                    return true;
                }

                @Override
                public boolean performContextMenuAction(int id) {
                    syncEditableDiff();
                    resetComposition();
                    if (id == android.R.id.selectAll) {
                        queue.add("A:select_all");
                        return true;
                    } else if (id == android.R.id.copy) {
                        queue.add("A:copy");
                        return true;
                    } else if (id == android.R.id.cut) {
                        queue.add("A:cut");
                        return true;
                    } else if (id == android.R.id.paste
                            || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M
                                    && id == android.R.id.pasteAsPlainText)) {
                        queue.add("A:paste");
                        return true;
                    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && id == android.R.id.undo) {
                        queue.add("A:undo");
                        return true;
                    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && id == android.R.id.redo) {
                        queue.add("A:redo");
                        return true;
                    }
                    return super.performContextMenuAction(id);
                }

                @Override
                public boolean sendKeyEvent(KeyEvent event) {
                    if (event == null) {
                        return false;
                    }
                    // Let hardware-keyboard modifier shortcuts (Ctrl+C/V/X/A/Z/D,
                    // Alt+..., Meta+...) fall through to NativeActivity so winit
                    // delivers them with full modifier state.
                    if (event.isCtrlPressed() || event.isAltPressed() || event.isMetaPressed()) {
                        return false;
                    }
                    if (event.getAction() == KeyEvent.ACTION_DOWN) {
                        int code = event.getKeyCode();
                        String keyPrefix = event.isShiftPressed() ? "KS:" : "K:";
                        if (code == KeyEvent.KEYCODE_DEL) {
                            int selStart = android.text.Selection.getSelectionStart(editable);
                            int selEnd = android.text.Selection.getSelectionEnd(editable);
                            if (selStart < 0) {
                                selStart = editable.length();
                            }
                            if (selEnd < 0) {
                                selEnd = editable.length();
                            }
                            if (selStart != selEnd) {
                                editable.delete(Math.min(selStart, selEnd), Math.max(selStart, selEnd));
                                syncEditableDiff();
                            } else if (selStart > 0) {
                                int prev = Character.offsetByCodePoints(editable, selStart, -1);
                                editable.delete(prev, selStart);
                                syncEditableDiff();
                            } else {
                                queue.add("B:1");
                            }
                            return true;
                        } else if (code == KeyEvent.KEYCODE_FORWARD_DEL) {
                            queue.add("K:del");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add("E");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_TAB) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "tab");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_DPAD_LEFT) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "left");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_DPAD_RIGHT) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "right");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_DPAD_UP) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "up");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_DPAD_DOWN) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "down");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_MOVE_HOME) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "home");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_MOVE_END) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add(keyPrefix + "end");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_COPY) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add("A:copy");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_CUT) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add("A:cut");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_PASTE) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add("A:paste");
                            return true;
                        } else if (code == KeyEvent.KEYCODE_ESCAPE) {
                            syncEditableDiff();
                            resetComposition();
                            queue.add("K:esc");
                            return true;
                        }
                        int ch = event.getUnicodeChar();
                        if (ch >= 0x20) {
                            commitText(new String(Character.toChars(ch)), 1);
                            return true;
                        }
                    }
                    return true;
                }
            };
        }
    }

    public void setOrientationMode(int mode) {
        runOnUiThread(() -> {
            int orientation;
            if (mode == 1) {
                orientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE;
            } else if (mode == 2) {
                orientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT;
            } else if (mode == 3) {
                orientation = ActivityInfo.SCREEN_ORIENTATION_LOCKED;
            } else {
                orientation = ActivityInfo.SCREEN_ORIENTATION_FULL_USER;
            }
            setRequestedOrientation(orientation);
        });
    }

    @SuppressWarnings("deprecation")
    public void performHaptic(int kind) {
        try {
            Vibrator vib = (Vibrator) getSystemService(Context.VIBRATOR_SERVICE);
            if (vib == null || !vib.hasVibrator()) {
                return;
            }
            long ms = (kind == 2) ? 30 : (kind == 1 ? 15 : 8);
            int amp = (kind == 2) ? 200 : (kind == 1 ? 120 : 60);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                vib.vibrate(VibrationEffect.createOneShot(ms, amp));
            } else {
                vib.vibrate(ms);
            }
        } catch (Exception ignored) {
        }
    }

    public void clipboardSet(String text) {
        safeNativeHasClipboardText(text != null && !text.isEmpty());
        runOnUiThread(() -> {
            try {
                ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("Rustudio", text != null ? text : ""));
                }
            } catch (Exception ignored) {
            }
        });
    }

    public String clipboardGet() {
        AtomicReference<String> out = new AtomicReference<>(null);
        CountDownLatch latch = new CountDownLatch(1);
        runOnUiThread(() -> {
            try {
                ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null && cm.hasPrimaryClip()) {
                    ClipData clip = cm.getPrimaryClip();
                    if (clip != null && clip.getItemCount() > 0) {
                        CharSequence seq = clip.getItemAt(0).coerceToText(this);
                        if (seq != null) {
                            out.set(seq.toString());
                        }
                    }
                }
            } catch (Exception ignored) {
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(1500, TimeUnit.MILLISECONDS);
        } catch (InterruptedException ignored) {
        }
        return out.get();
    }

    public boolean shareText(String title, String text) {
        runOnUiThread(() -> {
            try {
                Intent send = new Intent(Intent.ACTION_SEND);
                send.setType("text/plain");
                if (title != null && !title.isEmpty()) {
                    send.putExtra(Intent.EXTRA_SUBJECT, title);
                }
                send.putExtra(Intent.EXTRA_TEXT, text != null ? text : "");
                startActivity(Intent.createChooser(send, title != null && !title.isEmpty() ? title : "Share"));
            } catch (Exception e) {
                Log.w(TAG, "shareText failed", e);
            }
        });
        return true;
    }

    public void openUrl(String url) {
        if (url == null || url.isEmpty()) {
            return;
        }
        runOnUiThread(() -> {
            Uri uri = Uri.parse(url);
            String scheme = uri.getScheme();
            boolean isWeb = "http".equalsIgnoreCase(scheme) || "https".equalsIgnoreCase(scheme);
            try {
                Intent view = new Intent(Intent.ACTION_VIEW, uri);
                if (isWeb) {
                    // Use Chrome Custom Tabs protocol extras (no AndroidX dependency) so
                    // Quick Sign-In stays in Rustudio's task stack without backgrounding.
                    Bundle extras = new Bundle();
                    extras.putBinder("android.support.customtabs.extra.SESSION", null);
                    view.putExtras(extras);
                    view.putExtra("android.support.customtabs.extra.TITLE_VISIBILITY", 1);
                }
                startActivity(view);
            } catch (Exception first) {
                try {
                    Intent fallback = new Intent(Intent.ACTION_VIEW, uri);
                    fallback.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    startActivity(fallback);
                } catch (Exception e) {
                    Log.w(TAG, "openUrl failed: " + url, e);
                }
            }
        });
    }

    public boolean isLowMemory() {
        if (lowMemoryFlag.getAndSet(false)) {
            return true;
        }
        ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
        if (am != null) {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            am.getMemoryInfo(mi);
            return mi.lowMemory;
        }
        return false;
    }

    public int getAvailableMemoryMb() {
        ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
        if (am != null) {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            am.getMemoryInfo(mi);
            return (int) (mi.availMem / (1024L * 1024L));
        }
        return 0;
    }

    public String takePendingOpenPath() {
        return pendingOpenPath.getAndSet(null);
    }

    public void showAlert(String title, String body) {
        runOnUiThread(() -> {
            try {
                new AlertDialog.Builder(this)
                    .setTitle(title != null ? title : "Rustudio")
                    .setMessage(body != null ? body : "")
                    .setPositiveButton("OK", null)
                    .show();
            } catch (Exception e) {
                Log.w(TAG, "showAlert failed", e);
            }
        });
    }

    private File exportsBase() {
        File base = getExternalFilesDir("Exports");
        if (base == null) {
            base = new File(getFilesDir(), "exports");
        }
        if (!base.exists()) {
            base.mkdirs();
        }
        return base;
    }

    private String fallbackExportPath(String defaultName) {
        String safeName = (defaultName != null && !defaultName.isEmpty()) ? defaultName : "place.rbxl";
        safeName = safeName.replace('/', '_').replace('\\', '_');
        return new File(exportsBase(), safeName).getAbsolutePath();
    }

    public String runFileDialog(int mode, String title, String defaultName, String extensionsCsv) {
        // Open single (0), multiple (1), folder (2), or save/export (3) via Storage Access Framework.
        CountDownLatch latch;
        synchronized (fileDialogLock) {
            if (fileDialogLatch != null) {
                return null;
            }
            fileDialogResult = null;
            pendingSaveDefaultName = (defaultName != null && !defaultName.isEmpty()) ? defaultName : "place.rbxl";
            fileDialogLatch = new CountDownLatch(1);
            latch = fileDialogLatch;
        }

        runOnUiThread(() -> {
            try {
                if (mode == 3) {
                    Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                    intent.addCategory(Intent.CATEGORY_OPENABLE);
                    intent.setType("application/octet-stream");
                    intent.putExtra(Intent.EXTRA_TITLE, pendingSaveDefaultName);
                    startActivityForResult(intent, REQ_SAVE_DIALOG);
                } else if (mode == 2) {
                    Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                    intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                    startActivityForResult(intent, REQ_FOLDER_DIALOG);
                } else {
                    Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                    intent.addCategory(Intent.CATEGORY_OPENABLE);
                    intent.setType("*/*");
                    if (mode == 1) {
                        intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                    }
                    startActivityForResult(intent, REQ_FILE_DIALOG);
                }
            } catch (Exception e) {
                Log.w(TAG, "Failed to launch SAF picker (mode=" + mode + ")", e);
                if (mode == 3) {
                    finishFileDialog(fallbackExportPath(pendingSaveDefaultName));
                } else {
                    finishFileDialog(null);
                }
            }
        });

        try {
            latch.await();
        } catch (InterruptedException ignored) {
            finishFileDialog(null);
        }
        return fileDialogResult;
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode == REQ_SAVE_DIALOG) {
            if (resultCode != RESULT_OK || data == null || data.getData() == null) {
                finishFileDialog(null);
                return;
            }
            final Uri saveUri = data.getData();
            String defName = pendingSaveDefaultName;
            String chosenName = queryDisplayName(saveUri);
            if (chosenName == null || chosenName.trim().isEmpty()) {
                chosenName = defName;
            }
            chosenName = chosenName.replace('/', '_').replace('\\', '_');
            int defDot = defName.lastIndexOf('.');
            if (defDot > 0 && defDot + 1 < defName.length()) {
                String defExt = defName.substring(defDot);
                // DocumentsUI often appends ".bin" for application/octet-stream (e.g. "place.rbxl.bin").
                if (!defExt.equalsIgnoreCase(".bin")
                        && chosenName.length() > 4
                        && chosenName.regionMatches(true, chosenName.length() - 4, ".bin", 0, 4)) {
                    chosenName = chosenName.substring(0, chosenName.length() - 4);
                }
                String lower = chosenName.toLowerCase(java.util.Locale.ROOT);
                boolean hasKnownExt = lower.endsWith(defExt.toLowerCase(java.util.Locale.ROOT))
                        || lower.endsWith(".rbxl")
                        || lower.endsWith(".rbxlx")
                        || lower.endsWith(".rbxm")
                        || lower.endsWith(".rbxmx")
                        || lower.endsWith(".lua")
                        || lower.endsWith(".luau")
                        || lower.endsWith(".png")
                        || lower.endsWith(".json")
                        || lower.endsWith(".obj")
                        || lower.endsWith(".gltf")
                        || lower.endsWith(".glb");
                if (!hasKnownExt) {
                    chosenName = chosenName + defExt;
                }
            }
            final File stageDir = new File(exportsBase(), "saf_" + System.currentTimeMillis());
            if (!stageDir.exists()) {
                stageDir.mkdirs();
            }
            final File staged = new File(stageDir, chosenName);
            final String expectedStem = chosenName.indexOf('.') > 0
                ? chosenName.substring(0, chosenName.lastIndexOf('.'))
                : chosenName;
            Thread flusher = new Thread(() -> flushStagedExportToUri(stageDir, staged, expectedStem, saveUri), "saf-export-flush");
            flusher.setDaemon(true);
            flusher.start();
            finishFileDialog(staged.getAbsolutePath());
            return;
        }
        if (requestCode == REQ_FOLDER_DIALOG) {
            if (resultCode != RESULT_OK || data == null || data.getData() == null) {
                finishFileDialog(null);
                return;
            }
            final Uri treeUri = data.getData();
            new Thread(() -> {
                String copied = null;
                try {
                    copied = copyTreeUriToImports(treeUri);
                } catch (Throwable t) {
                    Log.w(TAG, "saf-folder-copy failed", t);
                } finally {
                    finishFileDialog(copied);
                }
            }, "saf-folder-copy").start();
            return;
        }
        if (requestCode == REQ_FILE_DIALOG) {
            if (resultCode != RESULT_OK || data == null) {
                finishFileDialog(null);
                return;
            }
            final List<Uri> uris = new ArrayList<>();
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    Uri u = clip.getItemAt(i).getUri();
                    if (u != null) {
                        uris.add(u);
                    }
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
            if (uris.isEmpty()) {
                finishFileDialog(null);
                return;
            }
            new Thread(() -> {
                String result = null;
                try {
                    List<String> paths = new ArrayList<>();
                    for (Uri u : uris) {
                        String p = copyUriToImports(u);
                        if (p != null) {
                            paths.add(p);
                        }
                    }
                    if (!paths.isEmpty()) {
                        StringBuilder sb = new StringBuilder();
                        for (int i = 0; i < paths.size(); i++) {
                            if (i > 0) sb.append('\n');
                            sb.append(paths.get(i));
                        }
                        result = sb.toString();
                    }
                } catch (Throwable t) {
                    Log.w(TAG, "saf-file-copy failed", t);
                } finally {
                    finishFileDialog(result);
                }
            }, "saf-file-copy").start();
            return;
        }
        super.onActivityResult(requestCode, resultCode, data);
    }

    private void finishFileDialog(String result) {
        synchronized (fileDialogLock) {
            fileDialogResult = result;
            if (fileDialogLatch != null) {
                fileDialogLatch.countDown();
                fileDialogLatch = null;
            }
        }
    }

    private void showToast(final String message) {
        if (message == null || message.isEmpty()) {
            return;
        }
        runOnUiThread(() -> {
            try {
                Toast.makeText(RustudioActivity.this, message, Toast.LENGTH_LONG).show();
            } catch (Exception e) {
                Log.w(TAG, "showToast failed", e);
            }
        });
    }

    private OutputStream openSafOutputStream(Uri dstUri) throws IOException {
        try {
            OutputStream out = getContentResolver().openOutputStream(dstUri, "wt");
            if (out != null) {
                return out;
            }
        } catch (IllegalArgumentException | UnsupportedOperationException | IOException firstErr) {
            Log.w(TAG, "openOutputStream(\"wt\") failed for " + dstUri + ", retrying with \"w\"", firstErr);
            try {
                OutputStream out = getContentResolver().openOutputStream(dstUri, "w");
                if (out != null) {
                    return out;
                }
            } catch (IllegalArgumentException | UnsupportedOperationException | IOException secondErr) {
                Log.w(TAG, "openOutputStream(\"w\") failed for " + dstUri + ", retrying default mode", secondErr);
                OutputStream out = getContentResolver().openOutputStream(dstUri);
                if (out != null) {
                    return out;
                }
                throw new IOException("Unable to open SAF destination stream: " + secondErr.getMessage(), secondErr);
            }
        }
        throw new IOException("ContentResolver returned null OutputStream for " + dstUri);
    }

    private void flushStagedExportToUri(File stageDir, File primary, String expectedStem, Uri dstUri) {
        long deadline = System.currentTimeMillis() + 300_000L;
        File ready = null;
        long prevLen = -1L;
        long prevMod = -1L;
        int stablePolls = 0;
        while (System.currentTimeMillis() < deadline) {
            try {
                Thread.sleep(150L);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return;
            }
            File[] files = stageDir.listFiles();
            if (files == null || files.length == 0) {
                continue;
            }
            boolean hasTmp = false;
            File candidate = primary.isFile() && primary.length() > 0 ? primary : null;
            File fallbackCandidate = null;
            int regularCount = 0;
            for (File f : files) {
                if (!f.isFile()) {
                    continue;
                }
                String n = f.getName();
                if (n.endsWith(".tmp") || n.startsWith(".rustudio_")) {
                    hasTmp = true;
                } else if (!n.startsWith(".")) {
                    regularCount++;
                    if (f.length() > 0) {
                        if (candidate == null && n.startsWith(expectedStem)) {
                            candidate = f;
                        }
                        if (fallbackCandidate == null) {
                            fallbackCandidate = f;
                        }
                    }
                }
            }
            if (candidate == null && regularCount == 1 && fallbackCandidate != null) {
                candidate = fallbackCandidate;
            }
            if (hasTmp || candidate == null) {
                prevLen = -1L;
                prevMod = -1L;
                stablePolls = 0;
                continue;
            }
            long len = candidate.length();
            long mod = candidate.lastModified();
            if (len > 0 && len == prevLen && mod == prevMod) {
                stablePolls++;
                if (stablePolls >= 3) {
                    ready = candidate;
                    break;
                }
            } else {
                prevLen = len;
                prevMod = mod;
                stablePolls = 0;
            }
        }
        if (ready == null) {
            Log.w(TAG, "Timed out waiting for staged export in " + stageDir);
            File[] remaining = stageDir.listFiles();
            if (remaining == null || remaining.length == 0) {
                stageDir.delete();
            }
            return;
        }

        final long expectedBytes = ready.length();
        long copiedBytes = 0L;
        try {
            try (InputStream in = new BufferedInputStream(new FileInputStream(ready), 65536);
                 OutputStream rawOut = openSafOutputStream(dstUri);
                 OutputStream out = new BufferedOutputStream(rawOut, 65536)) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                    copiedBytes += n;
                }
                out.flush();
                rawOut.flush();
                if (rawOut instanceof FileOutputStream) {
                    try {
                        ((FileOutputStream) rawOut).getFD().sync();
                    } catch (IOException ignored) {
                    }
                }
                if (copiedBytes <= 0L || copiedBytes != expectedBytes) {
                    throw new IOException(
                        "Incomplete SAF write: copied " + copiedBytes + " of " + expectedBytes + " bytes"
                    );
                }
            }
            Log.i(TAG, "Flushed staged export (" + copiedBytes + " bytes) to " + dstUri);
            if (!ready.delete()) {
                Log.w(TAG, "Could not delete staged export file " + ready);
            }
            File[] remaining = stageDir.listFiles();
            if (remaining == null || remaining.length == 0) {
                stageDir.delete();
            }
        } catch (IOException e) {
            Log.e(TAG, "IOException flushing staged export to SAF URI " + dstUri, e);
            if (copiedBytes == 0L) {
                try {
                    DocumentsContract.deleteDocument(getContentResolver(), dstUri);
                } catch (Exception ignored) {
                }
            }
            String detail = e.getMessage() != null ? e.getMessage() : "I/O error";
            showToast("Save to File failed: " + detail);
        } catch (Exception e) {
            Log.e(TAG, "Failed to flush staged export to SAF URI " + dstUri, e);
            if (copiedBytes == 0L) {
                try {
                    DocumentsContract.deleteDocument(getContentResolver(), dstUri);
                } catch (Exception ignored) {
                }
            }
            String detail = e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName();
            showToast("Save to File failed: " + detail);
        }
    }

    private boolean hasRootProjectJson(Uri treeUri, String rootDocId) {
        Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, rootDocId);
        String[] proj = new String[] {
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        };
        try (Cursor c = getContentResolver().query(childrenUri, proj, null, null, null)) {
            if (c == null) {
                return false;
            }
            while (c.moveToNext()) {
                String name = c.getString(0);
                String mime = c.getString(1);
                if (name != null
                        && !DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)
                        && name.endsWith(".project.json")) {
                    return true;
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "hasRootProjectJson query failed", e);
        }
        return false;
    }

    private String copyTreeUriToImports(Uri treeUri) {
        try {
            String rootDocId = DocumentsContract.getTreeDocumentId(treeUri);
            String folderName = rootDocId;
            int slash = Math.max(folderName.lastIndexOf('/'), folderName.lastIndexOf(':'));
            if (slash >= 0 && slash + 1 < folderName.length()) {
                folderName = folderName.substring(slash + 1);
            }
            folderName = folderName.replaceAll("[^A-Za-z0-9._-]", "_");
            if (folderName.isEmpty()) {
                folderName = "folder_" + System.currentTimeMillis();
            }
            File base = new File(getFilesDir(), "imports/folders/" + folderName);
            deleteRecursive(base);
            if (!base.exists() && !base.mkdirs()) {
                return null;
            }
            if (!hasRootProjectJson(treeUri, rootDocId)) {
                Log.w(TAG, "Picked SAF folder has no *.project.json; skipping recursive copy");
                return base.getAbsolutePath();
            }
            copyDocTreeNode(treeUri, rootDocId, base, 0);
            return base.getAbsolutePath();
        } catch (Exception e) {
            Log.e(TAG, "Failed to copy SAF folder " + treeUri, e);
            return null;
        }
    }

    private void copyDocTreeNode(Uri treeUri, String parentDocId, File dstDir, int depth) {
        if (depth > 16) {
            return;
        }
        Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId);
        String[] proj = new String[] {
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        };
        try (Cursor c = getContentResolver().query(childrenUri, proj, null, null, null)) {
            if (c == null) {
                return;
            }
            while (c.moveToNext()) {
                String docId = c.getString(0);
                String name = c.getString(1);
                String mime = c.getString(2);
                if (name == null || name.isEmpty() || ".git".equals(name)) {
                    continue;
                }
                name = name.replace('/', '_').replace('\\', '_');
                if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                    File sub = new File(dstDir, name);
                    if (!sub.exists()) {
                        sub.mkdirs();
                    }
                    copyDocTreeNode(treeUri, docId, sub, depth + 1);
                } else {
                    Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
                    File dst = new File(dstDir, name);
                    try (InputStream in = getContentResolver().openInputStream(docUri);
                         OutputStream out = new FileOutputStream(dst)) {
                        if (in != null) {
                            byte[] buf = new byte[65536];
                            int n;
                            while ((n = in.read(buf)) > 0) {
                                out.write(buf, 0, n);
                            }
                        }
                    } catch (Exception e) {
                        Log.w(TAG, "Skipped file in SAF folder: " + name, e);
                    }
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "Query failed for SAF folder node: " + parentDocId, e);
        }
    }

    private static void deleteRecursive(File f) {
        if (f == null || !f.exists()) {
            return;
        }
        if (f.isDirectory()) {
            File[] kids = f.listFiles();
            if (kids != null) {
                for (File k : kids) {
                    deleteRecursive(k);
                }
            }
        }
        f.delete();
    }

    private String copyUriToImports(Uri uri) {
        if (uri == null) {
            return null;
        }
        String name = queryDisplayName(uri);
        if (name == null || name.isEmpty()) {
            name = "imported_" + System.currentTimeMillis();
        }
        name = name.replace('/', '_').replace('\\', '_');
        File importsDir = new File(getFilesDir(), "imports");
        if (!importsDir.exists()) {
            importsDir.mkdirs();
        }
        File dst = new File(importsDir, name);
        try (InputStream in = getContentResolver().openInputStream(uri);
             OutputStream out = new FileOutputStream(dst)) {
            if (in == null) {
                return null;
            }
            byte[] buf = new byte[65536];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            return dst.getAbsolutePath();
        } catch (Exception e) {
            Log.e(TAG, "Failed to copy URI " + uri, e);
            return null;
        }
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, new String[] { OpenableColumns.DISPLAY_NAME }, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    return c.getString(idx);
                }
            }
        } catch (Exception ignored) {
        }
        return uri.getLastPathSegment();
    }

    public boolean isTestLoop() {
        return isTestLoopLaunch;
    }

    public boolean isChromeOs() {
        try {
            android.content.pm.PackageManager pm = getPackageManager();
            if (pm != null && (pm.hasSystemFeature("org.chromium.arc")
                    || pm.hasSystemFeature("org.chromium.arc.device_management"))) {
                return true;
            }
        } catch (Exception ignored) {
        }
        return false;
    }

    public boolean hasHardwareKeyboard() {
        try {
            android.content.res.Configuration cfg = getResources().getConfiguration();
            if (cfg != null
                    && cfg.keyboard == android.content.res.Configuration.KEYBOARD_QWERTY
                    && cfg.hardKeyboardHidden != android.content.res.Configuration.HARDKEYBOARDHIDDEN_YES) {
                return true;
            }
        } catch (Exception ignored) {
        }
        return false;
    }

    public float getSmallestScreenWidthDp() {
        float dp;
        android.content.res.Configuration cfg = getResources().getConfiguration();
        if (cfg != null
                && cfg.smallestScreenWidthDp != android.content.res.Configuration.SMALLEST_SCREEN_WIDTH_DP_UNDEFINED
                && cfg.smallestScreenWidthDp > 0) {
            dp = (float) cfg.smallestScreenWidthDp;
        } else {
            DisplayMetrics dm = getResources().getDisplayMetrics();
            float density = dm.density > 0.0f ? dm.density : 1.0f;
            dp = Math.min(dm.widthPixels, dm.heightPixels) / density;
        }
        if (isChromeOs()) {
            return Math.max(dp, 800.0f);
        }
        return dp;
    }

    public int getTestLoopScenario() {
        return testLoopScenario;
    }

    public void finishCleanly() {
        runOnUiThread(this::finish);
    }

    public String getExternalLogsDir() {
        File dir = getExternalFilesDir("Logs");
        if (dir == null) {
            dir = new File(getFilesDir(), "logs");
        }
        if (!dir.exists()) {
            dir.mkdirs();
        }
        return dir.getAbsolutePath();
    }

    public String getDeviceModelTag() {
        String model = Build.MODEL != null ? Build.MODEL : "android";
        return model.replaceAll("[^A-Za-z0-9_-]", "_");
    }

    @SuppressWarnings("deprecation")
    public String getDeviceInfo() {
        DisplayMetrics dm = getResources().getDisplayMetrics();
        int widthPx = dm.widthPixels;
        int heightPx = dm.heightPixels;
        int dpi = dm.densityDpi;
        float refreshHz = 60.0f;
        try {
            Display d = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R)
                ? getDisplay()
                : getWindowManager().getDefaultDisplay();
            if (d != null) {
                refreshHz = d.getRefreshRate();
            }
        } catch (Exception ignored) {
        }
        long totalMb = 0;
        long availMb = 0;
        ActivityManager am = (ActivityManager) getSystemService(Context.ACTIVITY_SERVICE);
        if (am != null) {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            am.getMemoryInfo(mi);
            totalMb = mi.totalMem / (1024L * 1024L);
            availMb = mi.availMem / (1024L * 1024L);
        }
        String soc = "unknown";
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (Build.SOC_MODEL != null && !Build.SOC_MODEL.isEmpty()) {
                soc = Build.SOC_MODEL;
            }
        }
        String abi = (Build.SUPPORTED_ABIS != null && Build.SUPPORTED_ABIS.length > 0)
            ? Build.SUPPORTED_ABIS[0]
            : "unknown";
        int cores = Runtime.getRuntime().availableProcessors();
        return "mfr=" + Build.MANUFACTURER
            + " model=" + Build.MODEL
            + " dev=" + Build.DEVICE
            + " hw=" + Build.HARDWARE
            + " soc=" + soc
            + " api=" + Build.VERSION.SDK_INT
            + " rel=" + Build.VERSION.RELEASE
            + " abi=" + abi
            + " screen=" + widthPx + "x" + heightPx + "@" + Math.round(refreshHz) + "Hz"
            + " dpi=" + dpi
            + " ram=" + totalMb + "MiB"
            + " avail=" + availMb + "MiB"
            + " cores=" + cores;
    }

    public long getAppVersionCode() {
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(getPackageName(), 0);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                return pi.getLongVersionCode();
            }
            @SuppressWarnings("deprecation")
            long code = pi.versionCode;
            return code;
        } catch (Exception e) {
            return 0L;
        }
    }

    public String getPrimaryAbi() {
        if (Build.SUPPORTED_ABIS != null && Build.SUPPORTED_ABIS.length > 0) {
            return Build.SUPPORTED_ABIS[0];
        }
        return "arm64-v8a";
    }

    public boolean canInstallPackages() {
        try {
            return getPackageManager().canRequestPackageInstalls();
        } catch (Exception e) {
            return false;
        }
    }

    public String installApk(String apkPath) {
        if (apkPath == null || apkPath.isEmpty()) {
            return "ERR:empty apk path";
        }
        File f = new File(apkPath);
        if (!f.isFile() || f.length() <= 0) {
            return "ERR:downloaded APK file is missing";
        }
        try {
            if (!getPackageManager().canRequestPackageInstalls()) {
                runOnUiThread(() -> {
                    try {
                        Intent intent = new Intent(
                            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:" + getPackageName())
                        );
                        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                        startActivity(intent);
                    } catch (Exception e) {
                        Log.w(TAG, "Failed to open unknown app sources settings", e);
                    }
                });
                return "PERMISSION_REQUIRED";
            }
            PackageInstaller installer = getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            params.setAppPackageName(getPackageName());
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
            }
            int sessionId = installer.createSession(params);
            try (PackageInstaller.Session session = installer.openSession(sessionId)) {
                try (InputStream in = new FileInputStream(f);
                     OutputStream out = session.openWrite("rustudio-update.apk", 0, f.length())) {
                    byte[] buf = new byte[65536];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        out.write(buf, 0, n);
                    }
                    session.fsync(out);
                }
                Intent callbackIntent = new Intent(this, RustudioActivity.class);
                callbackIntent.setAction(ACTION_INSTALL_STATUS);
                int flags = PendingIntent.FLAG_UPDATE_CURRENT;
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    flags |= PendingIntent.FLAG_MUTABLE;
                }
                PendingIntent pi = PendingIntent.getActivity(this, sessionId, callbackIntent, flags);
                session.commit(pi.getIntentSender());
            }
            return "OK";
        } catch (Exception e) {
            Log.e(TAG, "installApk failed", e);
            return "ERR:" + e.getMessage();
        }
    }
}
