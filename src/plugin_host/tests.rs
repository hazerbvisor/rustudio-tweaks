//! Plugin host tests: plugins run against a live edit document, the way the
//! editor drives them (PluginHost::tick once a frame).

use std::sync::Arc;

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};

use super::*;

/// Settings go to a per-process temp folder (one for every test module:
/// RUSTUDIO_PLUGIN_DATA is process-wide, so a second folder set by another
/// module's tests would move the files under a running test).
pub(crate) fn temp_data() {
    // (the engine's `__rs_…` internals are hidden in the shipped binary and
    // in a non-test build of the engine crate; plugin tests drive them)
    rustudio_engine::globals_parity::show_internals(true);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("rustudio-plugin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("RUSTUDIO_PLUGIN_DATA", &dir);
    });
}

/// A plugin model holding one Script with `src` (plus `extra` items).
fn tree(src: &str, extra: Vec<InstanceBuilder>) -> Arc<WeakDom> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(root, InstanceBuilder::new("Script").with_name("Main").with_property("Source", src.to_string()));
    for e in extra {
        dom.insert(root, e);
    }
    Arc::new(dom)
}

fn source(name: &str, src: &str) -> PluginSource {
    PluginSource::Tree { name: format!("user_{name}.rbxmx"), asset_id: None, dom: tree(src, vec![]) }
}

/// Output lines without their " — source" suffix.
fn lines(h: &mut PluginHost) -> Vec<String> {
    h.take_log()
        .into_iter()
        .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
        .collect()
}

fn frames(h: &mut PluginHost, doc: &mut Document, n: usize) {
    for _ in 0..n {
        h.tick(doc, 1.0 / 60.0, true, false);
    }
}

fn has(out: &[String], want: &str) -> bool {
    out.iter().any(|l| l == want)
}

#[test]
fn plugin_runs_in_the_edit_document() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source(
        "Basic",
        r#"
        print("start", typeof(plugin), plugin.ClassName, plugin.Name, script.Name, script.Parent == plugin, plugin.Parent)
        printidentity("ident")
        local RS = game:GetService("RunService")
        print("rs", RS:IsEdit(), RS:IsRunning(), RS:IsStudio(), RS:IsClient(), RS:IsServer(), RS:IsRunMode(), time())
        print("caps", pcall(settings), (pcall(function() return game:GetService("CoreGui") end)))
        print("children", #plugin:GetChildren(), plugin:GetChildren()[2].ClassName)
        local p = Instance.new("Part")
        p.Name = "FromPlugin"
        p.Parent = workspace
        local hb, rs = 0, 0
        RS.Heartbeat:Connect(function() hb += 1 end)
        RS.RenderStepped:Connect(function() rs += 1 end)
        local st = 0
        pcall(function() RS.Stepped:Connect(function() st += 1 end) end)
        task.wait(0.1)
        print("frames", hb >= 5, rs >= 5, st)
        print("loadstring", loadstring("return 1 + 1")())
        "#,
    ))
    .unwrap();
    assert!(!doc.dirty());
    frames(&mut h, &mut doc, 12);
    let out = lines(&mut h);
    assert!(has(&out, "start Instance Plugin user_Basic.rbxmx Main true nil"), "{out:#?}");
    assert!(has(&out, "ident 5"), "{out:#?}");
    assert!(has(&out, "Current asset id is -2"), "{out:#?}");
    assert!(has(&out, "rs true false true true true false 0"), "{out:#?}");
    assert!(has(&out, "caps true true"), "{out:#?}");
    assert!(has(&out, "children 2 MultipleDocumentInterfaceInstance"), "{out:#?}");
    assert!(has(&out, "frames true true 0"), "{out:#?}");
    assert!(has(&out, "loadstring 2"), "{out:#?}");
    // The plugin's Part is in the editor's own document, not a copy.
    let ws = doc.workspace().unwrap();
    assert!(doc.find_named(ws, "FromPlugin").is_some());
    // The plugin's own tree is not in the DataModel and doesn't dirty it…
    let root = doc.dom.root_ref();
    assert!(doc.dom.descendants_of(root).all(|i| i.class != "Plugin"));
    // …but its edit of the place does.
    assert!(doc.dirty());
    assert_eq!(h.loaded()[0].running, true);
}

#[test]
fn temporary_camera_preview_does_not_dirty_baseplate() {
    temp_data();
    let mut doc = crate::start_page::templates::baseplate();
    let mut h = PluginHost::default();
    h.load(source("CameraPreview", r#"
        local preview = Instance.new("Folder")
        preview.Archivable = false
        preview.Parent = workspace.CurrentCamera
        Instance.new("Part", preview)
        task.wait()
        preview:Destroy()
        print("removed")
    "#)).unwrap();
    frames(&mut h, &mut doc, 6);
    let out = lines(&mut h);
    assert!(has(&out, "removed"), "{out:?}");
    assert!(!doc.dirty());
}

#[test]
fn destroying_plugin_ui_keeps_the_place_saved() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source("TransientUI", r#"
        local info = DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Left, true, true, 200, 200, 100, 100)
        local widget = plugin:CreateDockWidgetPluginGui("Transient", info)
        local frame = Instance.new("Frame", widget)
        Instance.new("TextLabel", frame)
        task.wait()
        frame:Destroy()
        print("removed")
    "#)).unwrap();
    frames(&mut h, &mut doc, 6);
    let out = lines(&mut h);
    assert!(has(&out, "removed"), "{out:?}");
    assert!(!doc.dirty());
}

#[test]
fn own_bookkeeping_keeps_the_place_saved() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let base_place_rev = doc.place_revision;
    h.load(source("Quiet", "local f = Instance.new('Folder') f.Parent = plugin print('ok')")).unwrap();
    frames(&mut h, &mut doc, 3);
    assert!(has(&lines(&mut h), "ok"));
    assert!(!doc.dirty(), "a plugin working on its own instances must not dirty the place");
    assert_eq!(doc.place_revision, base_place_rev, "plugin bookkeeping must not bump place_revision");

    // Even on an already-dirty document (such as a Team Create session after
    // earlier synced edits), plugin ticks that only create/update/destroy
    // orphan or plugin-owned instances must NOT bump `place_revision`.
    let ws = doc.workspace().unwrap();
    let _p = doc.insert(ws, InstanceBuilder::new("Part").with_name("SyncedEdit"));
    assert!(doc.dirty());
    let post_disconnect_rev = doc.place_revision;
    h.load(source(
        "OrphanBookkeeping",
        r#"
        local RS = game:GetService("RunService")
        RS.Heartbeat:Connect(function()
            local tmp = Instance.new("Folder")
            tmp.Name = "Scratch"
            tmp.Parent = nil
            tmp:Destroy()
        end)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 4);
    assert_eq!(
        doc.place_revision, post_disconnect_rev,
        "orphan plugin bookkeeping on a dirty document must not bump place_revision"
    );
}

#[test]
fn editor_edits_reach_plugins_as_signals() {
    temp_data();
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let existing = doc.insert(ws, InstanceBuilder::new("Part").with_name("Existing"));
    let mut h = PluginHost::default();
    h.load(source(
        "Watch",
        r#"
        workspace.ChildAdded:Connect(function(c) print("added", c.Name) end)
        workspace.ChildRemoved:Connect(function(c) print("removed", c.Name) end)
        workspace.DescendantAdded:Connect(function(c) print("desc", c.Name) end)
        local e = workspace.Existing
        e.Changed:Connect(function(n) print("changed", n) end)
        e:GetPropertyChangedSignal("Name"):Connect(function() print("renamed to", e.Name) end)
        e.AncestryChanged:Connect(function(_, p) print("ancestry", p and p.Name) end)
        print("ready")
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 2);
    assert!(has(&lines(&mut h), "ready"));
    // The editor (not Lua) edits the document between frames.
    doc.insert(ws, InstanceBuilder::new("Part").with_name("NewOne"));
    doc.rename(existing, "Renamed");
    doc.set_props("Anchor", vec![(existing, ustr("Anchored"), Variant::Bool(true))], None);
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "added NewOne"), "{out:#?}");
    assert!(has(&out, "desc NewOne"), "{out:#?}");
    assert!(has(&out, "changed Name"), "{out:#?}");
    assert!(has(&out, "renamed to Renamed"), "{out:#?}");
    assert!(has(&out, "changed Anchored"), "{out:#?}");
    // Undo reaches them too.
    doc.undo();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "changed Anchored"), "{out:#?}");
    doc.remove(&[existing]);
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "removed Renamed"), "{out:#?}");
    assert!(has(&out, "ancestry nil"), "{out:#?}");
    // A plugin's own writes don't come back as edits.
    assert!(!out.iter().any(|l| l.starts_with("added FromPlugin")));
}

#[test]
fn modules_have_no_plugin_global_and_scripts_run_as_studio_picks() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let main = dom.insert(
        root,
        InstanceBuilder::new("Script")
            .with_name("Main")
            .with_property("Source", "print('main', typeof(require(script.Mod)))".to_string()),
    );
    dom.insert(main, InstanceBuilder::new("ModuleScript").with_name("Mod").with_property("Source", "print('mod plugin', plugin) printidentity('mod') return 1".to_string()));
    dom.insert(main, InstanceBuilder::new("Script").with_name("Nested").with_property("Source", "print('nested', typeof(plugin))".to_string()));
    dom.insert(main, InstanceBuilder::new("LocalScript").with_name("Loc").with_property("Source", "print('local')".to_string()));
    dom.insert(main, InstanceBuilder::new("Script").with_name("Off").with_property("Source", "print('off')".to_string()).with_property("Disabled", true));
    let rc = |v: u32| Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v));
    dom.insert(main, InstanceBuilder::new("Script").with_name("Srv").with_property("Source", "print('server ctx')".to_string()).with_property("RunContext", rc(1)));
    dom.insert(main, InstanceBuilder::new("Script").with_name("Cli").with_property("Source", "print('client ctx')".to_string()).with_property("RunContext", rc(2)));
    dom.insert(main, InstanceBuilder::new("Script").with_name("Plg").with_property("Source", "print('plugin ctx')".to_string()).with_property("RunContext", rc(3)));
    h.load(PluginSource::Tree { name: "user_Tree.rbxmx".into(), asset_id: None, dom: Arc::new(dom) }).unwrap();
    frames(&mut h, &mut doc, 2);
    let out = lines(&mut h);
    let order: Vec<String> = out.iter().filter(|l| !l.starts_with("Current asset")).cloned().collect();
    assert_eq!(order, ["mod plugin nil", "mod 5", "main number", "nested Instance", "local", "plugin ctx"], "{out:#?}");
}

#[test]
fn nested_model_entry_script_receives_plugin_global_and_creates_toolbar() {
    temp_data();
    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let container = dom.insert(root, InstanceBuilder::new("Folder").with_name("SyncServer"));
    let modules = dom.insert(container, InstanceBuilder::new("Folder").with_name("modules"));
    dom.insert(
        modules,
        InstanceBuilder::new("ModuleScript")
            .with_name("buttons")
            .with_property("Source", "return {}".to_string()),
    );
    dom.insert(
        container,
        InstanceBuilder::new("Script")
            .with_name("main")
            .with_property(
                "Source",
                r#"
                    assert(typeof(plugin) == "Instance", "nested entry Script did not receive plugin")
                    local button = plugin:CreateToolbar("Sync To serverStorage"):CreateButton("COPY", "", "")
                    button.Click:Connect(function() print("nested local clicked") end)
                "#
                .to_string(),
            ),
    );
    let id = host
        .load(PluginSource::Tree {
            name: "user_SyncStorage.rbxmx".into(),
            asset_id: None,
            dom: Arc::new(dom),
        })
        .unwrap();
    frames(&mut host, &mut doc, 2);

    let model = host.ui_model_for_edit(&doc);
    let button = model
        .groups
        .iter()
        .find(|g| g.plugin == id && g.name == "Sync To serverStorage")
        .and_then(|g| g.buttons.first())
        .expect("a Script below a model Folder must expose its plugin toolbar");
    assert_eq!(button.id, "COPY");
    assert!(host.loaded().iter().find(|p| p.id == id).is_some_and(|p| p.errors.is_empty()));

    host.trigger(Trigger::Fire(button.r, "Click"));
    frames(&mut host, &mut doc, 1);
    assert!(has(&lines(&mut host), "nested local clicked"));
}

#[test]
fn errors_are_attributed_and_reported() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source("Err", "local x = nil\nprint(x.y)")).unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "user_Err.rbxmx.Main:2: attempt to index nil with 'y'"), "{out:#?}");
    assert!(out.iter().any(|l| l.ends_with("Script 'user_Err.rbxmx.Main', Line 2")), "{out:#?}");
    let info = &h.loaded()[0];
    assert_eq!(info.errors, vec!["user_Err.rbxmx.Main:2: attempt to index nil with 'y'".to_string()]);
    assert!(h.result_json()[0]["errors"][0].as_str().unwrap().contains("attempt to index nil"));
}

#[test]
fn unload_fires_unloading_then_stops_everything() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let id = h
        .load(source(
            "Bye",
            r#"
            local n = 0
            game:GetService("RunService").Heartbeat:Connect(function() n += 1 end)
            task.spawn(function() while true do task.wait(0.05) _G.bye_ticks = n end end)
            plugin.Unloading:Connect(function() print("unloading", plugin.Parent, script.Parent == plugin) end)
            plugin.Destroying:Connect(function() print("destroying") end)
            "#,
        ))
        .unwrap();
    frames(&mut h, &mut doc, 10);
    h.unload(id);
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "unloading nil true"), "{out:#?}");
    assert!(!has(&out, "destroying"), "Studio fires no Destroying on unload: {out:#?}");
    assert!(h.loaded().is_empty());
}

/// A thread parked inside a required ModuleScript's function (Time +'s
/// PluginManager `repeat task.wait(1)`, AutoScale's StudioLoaded wait) ends
/// with the plugin: it never resumes into the unloaded Plugin.
#[test]
fn unload_stops_threads_waiting_inside_modules() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let module = InstanceBuilder::new("ModuleScript").with_name("Waiter").with_property(
        "Source",
        r#"
        local m = {}
        function m.later(p) task.wait(0.2) print("module resumed") p:CreateToolbar("after") end
        function m.signal(p) game:GetService("RunService").Heartbeat:Wait() task.wait(0.2) print("signal resumed") end
        return m
        "#
        .to_string(),
    );
    let dom = tree(
        r#"
        local W = require(script.Parent.Waiter)
        task.spawn(W.signal, plugin)
        W.later(plugin)
        print("main resumed")
        "#,
        vec![module],
    );
    let id = h.load(PluginSource::Tree { name: "user_ModWait.rbxmx".into(), asset_id: None, dom }).unwrap();
    frames(&mut h, &mut doc, 3);
    h.unload(id);
    frames(&mut h, &mut doc, 40);
    let out = lines(&mut h);
    assert!(!out.iter().any(|l| l.contains("resumed") || l.contains("not loaded")), "{out:#?}");
    assert!(h.loaded().is_empty());
}

#[test]
fn settings_round_trip_and_share_between_local_plugins() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source(
        "SetA",
        r#"
        plugin:SetSetting("st_n", 5)
        plugin:SetSetting("st_t", {a = 1, b = {true, "x"}})
        plugin:SetSetting("st_v", Vector3.new(1, 2, 3))
        plugin:SetSetting("st_e", Enum.Material.Grass)
        plugin:SetSetting("st_i", workspace)
        plugin:SetSetting("st_m", {1, 2, x = 3})
        plugin:SetSetting("st.dot", 7)
        plugin:SetSetting("st_nan", 0/0)
        print("getA", plugin:GetSetting("st_n"), plugin:GetSetting("st_t").b[2], plugin:GetSetting("st_v"),
            plugin:GetSetting("st_e"), plugin:GetSetting("st_i"), #plugin:GetSetting("st_m"),
            plugin:GetSetting("st_dot"), plugin:GetSetting("st_nan"), plugin:GetSetting("missing"))
        print("argerr", pcall(function() plugin:GetSetting() end))
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 1);
    h.load(source("GetB", "print('getB', plugin:GetSetting('st_n'))")).unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "getA 5 x 1, 2, 3 Grass Instance 2 7 nil nil"), "{out:#?}");
    assert!(has(&out, "argerr false Argument 1 missing or nil"), "{out:#?}");
    assert!(has(&out, "getB 5"), "{out:#?}");
    let file = settings::file("0");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("{ ") && text.contains("\"st_v\":\"1, 2, 3\""), "{text}");
}

#[test]
fn toolbar_button_and_action_fire_from_the_harness() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source(
        "Ui",
        r#"
        local tb = plugin:CreateToolbar("Tools")
        local b = tb:CreateButton("Go", "tip", "", "Go!")
        print("objs", tb.ClassName, tb.Name, tb.Parent, b.ClassName, b.Enabled)
        b.Click:Connect(function() print("click") end)
        local a = plugin:CreatePluginAction("act", "Act", "tip")
        print("action", a.ActionId, a.Name)
        a.Triggered:Connect(function() print("triggered") end)
        print("argerr", pcall(function() plugin:CreatePluginAction() end))
        print("dup", pcall(function() plugin:CreatePluginAction("act", "Act", "tip") end))
        local m = plugin:GetMouse()
        print("mouse", m.ClassName, m.Name, m.X, m.Y, m == plugin:GetMouse())
        local info = DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, true, false, 300, 200, 100, 80)
        print("info", tostring(info), info.FloatingXSize, pcall(function() return info.InitialDockState end))
        local w = plugin:CreateDockWidgetPluginGui("W", info)
        print("widget", w.ClassName, w.Name, w.Title, w.Enabled, w.Parent and w.Parent.Name)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 1);
    h.trigger(Trigger::parse("plugin-button:Tools/Go").unwrap());
    h.trigger(Trigger::parse("plugin-action:act").unwrap());
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "objs PluginToolbar Instance nil PluginToolbarButton true"), "{out:#?}");
    assert!(has(&out, "action user_Ui.rbxmx_act Instance"), "{out:#?}");
    assert!(has(&out, "argerr false Argument 3 missing or nil"), "{out:#?}");
    assert!(has(&out, "dup false This plugin cannot create more than one PluginAction with id: \"act\""), "{out:#?}");
    assert!(has(&out, "mouse PluginMouse Instance -1 -1 true"), "{out:#?}");
    assert!(
        has(&out, "info InitialDockState:Float InitialEnabled:1 InitialEnabledShouldOverrideRestore:0 FloatingXSize:300 FloatingYSize:200 MinWidth:100 MinHeight:80 300 false 'InitialDockState' is not a valid member of DockWidgetPluginGuiInfo"),
        "{out:#?}"
    );
    assert!(has(&out, "widget DockWidgetPluginGui PluginGui  true PluginGuiService"), "{out:#?}");
    assert!(has(&out, "click"), "{out:#?}");
    assert!(has(&out, "triggered"), "{out:#?}");
    let kinds: Vec<_> = h.ui_items().into_iter().map(|u| u.kind).collect();
    assert!(kinds.iter().any(|k| matches!(k, UiKind::Button { id, .. } if id == "Go")));
    assert!(kinds.iter().any(|k| matches!(k, UiKind::DockWidget { id, info } if id == "W" && info.initial_dock_state == "Float")));
    // The widget's service isn't saved with the place.
    let bytes = doc.encode_all(true).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("PluginGuiService"));
}

#[test]
fn selection_changes_announce_after_the_caller_yields() {
    temp_data();
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let a = doc.insert(ws, InstanceBuilder::new("Part").with_name("A"));
    let mut h = PluginHost::default();
    h.load(source(
        "Sel",
        r#"
        local S = game:GetService("Selection")
        local n = 0
        S.SelectionChanged:Connect(function() n += 1 print("changed", #S:Get()) end)
        S:Set({workspace.A})
        S:Add({workspace.A, workspace})
        print("right after", n, #S:Get())
        print("err1", pcall(function() S:Set({1}) end))
        print("err2", pcall(function() S:Set(workspace) end))
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "right after 0 2"), "{out:#?}");
    assert_eq!(out.iter().filter(|l| l.starts_with("changed")).count(), 2, "{out:#?}");
    assert!(has(&out, "err1 false Unable to cast value to Object"), "{out:#?}");
    assert!(has(&out, "err2 false Expected table argument, got userdata"), "{out:#?}");
    assert_eq!(doc.selection.len(), 2);
    // The editor selects: one SelectionChanged next frame.
    doc.selection = vec![a];
    frames(&mut h, &mut doc, 2);
    let out = lines(&mut h);
    assert_eq!(out, vec!["changed 1".to_string()], "{out:#?}");
}

#[test]
fn selection_changed_does_not_fire_handlers_connected_after_set() {
    temp_data();
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let a = doc.insert(ws, InstanceBuilder::new("Part").with_name("A"));
    doc.selection = vec![a];
    let mut h = PluginHost::default();
    h.load(source(
        "CaptureMouse",
        r#"
        local S = game:GetService("Selection")
        local before_n, after_n = 0, 0
        S.SelectionChanged:Connect(function() before_n += 1 end)
        S:Set({})
        -- Moon Animator's Window:CaptureMouse connects SelectionChanged right after Selection:Set({})
        -- and calls ReleaseFocus() when it fires; it must not observe its own preceding Set({}).
        S.SelectionChanged:Connect(function() after_n += 1 end)
        task.spawn(function()
            task.wait()
            task.wait()
            print("counts", before_n, after_n)
        end)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 4);
    let out = lines(&mut h);
    assert!(has(&out, "counts 1 0"), "{out:#?}");
}

#[test]
fn activation_is_one_plugin_at_a_time() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source("Act1", "plugin.Deactivation:Connect(function() print('act1 deactivated', plugin:IsActivated()) end) plugin:Activate(true) _G.act1 = plugin")).unwrap();
    frames(&mut h, &mut doc, 1);
    assert!(h.active_plugin().is_some());
    assert!(h.take_activation_change());
    h.load(source("Act2", "plugin:Activate(false) print('act2', plugin:IsActivated(), _G.act1:IsActivated()) plugin:Deactivate() plugin:Deactivate() print('act2 off', plugin:IsActivated())")).unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "act1 deactivated false"), "{out:#?}");
    assert!(has(&out, "act2 true false"), "{out:#?}");
    assert!(has(&out, "act2 off false"), "{out:#?}");
    assert!(h.active_plugin().is_none());
}

#[test]
fn local_toolbar_rebinds_to_the_new_edit_vm() {
    temp_data();
    let mut host = PluginHost::default();
    let mut first = Document::new_place();
    let local = host
        .load(source(
            "LocalToolbar",
            r#"
                local button = plugin:CreateToolbar("Local tools"):CreateButton("COPY", "", "")
                button.Click:Connect(function() print("local clicked") end)
            "#,
        ))
        .unwrap();
    frames(&mut host, &mut first, 1);
    let first_model = host.ui_model_for_edit(&first);
    let old_button = first_model
        .groups
        .iter()
        .find(|g| g.plugin == local)
        .and_then(|g| g.buttons.first())
        .map(|b| b.r)
        .expect("the local toolbar must be visible in the first VM");

    let mut next = Document::new_place();
    assert!(host.ui_model_for_edit(&next).groups.is_empty());
    frames(&mut host, &mut next, 2);
    let next_model = host.ui_model_for_edit(&next);
    let button = next_model
        .groups
        .iter()
        .find(|g| g.plugin == local)
        .and_then(|g| g.buttons.first())
        .expect("the local toolbar must be visible after the VM is recreated");
    assert_eq!(button.id, "COPY");
    assert_ne!(button.r, old_button);

    host.trigger(Trigger::Fire(button.r, "Click"));
    frames(&mut host, &mut next, 1);
    assert!(has(&lines(&mut host), "local clicked"));
}

#[test]
fn plugin_debug_service_is_available_to_plugin_identity() {
    temp_data();
    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    host.load(source(
        "PluginDebugger",
        r#"
            local service = game:GetService("PluginDebugService")
            print("plugin debug service", service.ClassName, service.Parent == game, game.PluginDebugService == service)
        "#,
    ))
    .unwrap();
    frames(&mut host, &mut doc, 1);
    assert!(has(&lines(&mut host), "plugin debug service PluginDebugService true true"));
}

#[test]
fn new_document_reloads_plugins() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source("Again", "print('loaded in', game.Name ~= nil)")).unwrap();
    frames(&mut h, &mut doc, 1);
    assert_eq!(lines(&mut h).iter().filter(|l| l.starts_with("loaded in")).count(), 1);
    let mut other = Document::new_place();
    frames(&mut h, &mut other, 1);
    assert_eq!(lines(&mut h).iter().filter(|l| l.starts_with("loaded in")).count(), 1);
}

#[test]
fn opening_a_place_starts_eager_builtins_once() {
    // Opening a place re-registers the built-ins (replace_builtins) and the
    // new document reloads running plugins: each must start once, or its
    // second start hits "Cannot create more than one button" (SimulationStep,
    // UIEditor on every place open).
    temp_data();
    let dir = std::env::temp_dir().join(format!("rustudio-builtin-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Script").with_name("Loader").with_property(
            "Source",
            r#"print("started")
            local ok, err = pcall(function() return plugin:CreateToolbar("OnceBar"):CreateButton("Go", "", "") end)
            print("button", ok, err)"#
                .to_string(),
        ),
    );
    let tops = dom.root().children().to_vec();
    let mut bin = Vec::new();
    rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
    // Not in the deferred manifests: loads eagerly, like SimulationStep.
    std::fs::write(dir.join("OnceTool.rbxm"), &bin).unwrap();

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load_builtin_dir(&dir, None).into_iter().for_each(|r| { r.unwrap(); });
    frames(&mut h, &mut doc, 2);
    let out = lines(&mut h);
    assert_eq!(out.iter().filter(|l| l.as_str() == "started").count(), 1, "{out:#?}");

    // The place switch: the editor's on-place-opened swaps the built-ins.
    let mut other = Document::new_place();
    h.specs.retain(|s| !s.source.is_builtin());
    h.load_builtin_dir(&dir, None).into_iter().for_each(|r| { r.unwrap(); });
    frames(&mut h, &mut other, 2);
    let out = lines(&mut h);
    assert_eq!(out.iter().filter(|l| l.as_str() == "started").count(), 1, "{out:#?}");
    assert!(out.iter().all(|l| !l.contains("Cannot create more than one button")), "{out:#?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn play_copies_run_with_play_values() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source("Both", "local RS = game:GetService('RunService') print('dm', RS:IsEdit(), RS:IsRunning(), RS:IsServer(), RS:IsClient()) printidentity('id')")).unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    assert!(has(&out, "dm true false true true"), "{out:#?}");
    // A Play server: the same plugin loads again there.
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(doc.clone_for_play("p".into()), RunMode::Play));
    rt.bind_globals().unwrap();
    h.load_into_play(&rt);
    rt.dispatch();
    h.unload_from_play(&rt);
    let w = rt.leave();
    let out: Vec<String> = w.output.iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()).collect();
    assert!(has(&out, "dm false true true false"), "{out:#?}");
    assert!(has(&out, "id 5"), "{out:#?}");
}

#[test]
fn plugins_folder_order() {
    let dir = std::env::temp_dir().join(format!("rustudio-plugin-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Sub/Deeper")).unwrap();
    for f in ["Zz.lua", "Aa.lua", "b.LUA", "Ab.rbxmx", "Zy.rbxmx", "M.rbxm", "skip.luau", "x.txt", "Sub/In.lua", "Sub/Deeper/D.lua", "Sub/no.rbxmx"] {
        std::fs::write(dir.join(f), "").unwrap();
    }
    let names: Vec<String> = source::dir_order(&dir).unwrap().iter().map(|s| s.plugin_name()).collect();
    assert_eq!(
        names,
        ["user_Aa.lua", "user_b.LUA", "user_Sub/Deeper/D.lua", "user_Sub/In.lua", "user_Zz.lua", "user_Ab.rbxmx", "user_Zy.rbxmx", "user_M.rbxm"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn turned_off_loads_nothing() {
    let mut h = PluginHost::default();
    h.set_enabled(false);
    assert!(h.load(source("No", "print('no')")).is_err());
    let mut doc = Document::new_place();
    frames(&mut h, &mut doc, 1);
    assert!(lines(&mut h).iter().all(|l| l != "no"));
}

#[test]
fn studio_theme_colors_as_studio() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source(
        "Theme",
        r#"
        local th = settings().Studio.Theme
        print("theme", th.ClassName, th.Name)
        print("bg", th:GetColor(Enum.StudioStyleGuideColor.MainBackground):ToHex(), th:GetColor("MainBackground"):ToHex())
        print("sb", th:GetColor(Enum.StudioStyleGuideColor.ScrollBar, Enum.StudioStyleGuideModifier.Pressed):ToHex())
        print("err", pcall(function() return th:GetColor() end))
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 1);
    let out = lines(&mut h);
    // Studio 0.747's Dark palette (studio_theme.txt).
    assert!(has(&out, "theme StudioTheme Dark"), "{out:#?}");
    assert!(has(&out, "bg 191a1f 191a1f"), "{out:#?}");
    assert!(has(&out, "sb 494d5a"), "{out:#?}");
    assert!(has(&out, "err false Argument 1 missing or nil"), "{out:#?}");
}

#[test]
fn input_object_changed_and_property_signals_fire_once_per_write() {
    temp_data();
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(source(
        "IoSignals",
        r#"
        local io = __rs_new_input_object({ UserInputType = Enum.UserInputType.MouseButton1 })
        local n, c = 0, {}
        io:GetPropertyChangedSignal("UserInputState"):Connect(function() n += 1 end)
        io.Changed:Connect(function(p) table.insert(c, p) end)
        io.UserInputState = Enum.UserInputState.End
        io.UserInputState = Enum.UserInputState.End -- same value: no signal
        io.Position = Vector3.new(1, 2, 0)
        local ok, err = pcall(function() return io:GetPropertyChangedSignal("Nope") end)
        print("io", n, table.concat(c, ","), ok, err)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 2);
    let out = lines(&mut h);
    assert!(has(&out, "io 1 UserInputState,Position false Nope is not a valid property name."), "{out:#?}");
}

#[test]
fn command_identity_gets_plugin_manager_interface() {
    use rustudio_engine::runtime::security::{with_main_identity, COMMAND};

    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(Document::new_place(), RunMode::Run));
    rt.bind_globals().unwrap();
    let class = with_main_identity(&rt.lua, COMMAND, || {
        rt.lua.load("return PluginManager().ClassName").eval::<String>()
    }).unwrap();
    assert_eq!(class, "PluginManagerInterface");
}

#[test]
fn builtin_plugin_runs_at_identity_6_with_roblox_script_capabilities() {
    temp_data();
    let dir = std::env::temp_dir().join(format!("rustudio-builtin-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Write a minimal valid binary .rbxm with a Script whose Source is Luau bytecode or plain string.
    // CoreScripts/BuiltInPlugins decode plain strings too when Source isn't ProtectedString.
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Script").with_name("Loader").with_property(
            "Source",
            r#"
            printidentity("bi")
            print("name", plugin.Name)
            print("dm", plugin.HostDataModelType.Name, plugin.HostDataModelTypeIsCurrent)
            local mdi = plugin.MultipleDocumentInterfaceInstance
            print("mdi", mdi and mdi.ClassName, mdi and mdi.FocusedDataModelSession and mdi.FocusedDataModelSession.CurrentDataModelType.Name)
            local okf, fv = pcall(function() return game:DefineFastFlag("BuiltInTestFlag", true) end)
            print("flag", okf, fv)
            local w = plugin:CreateDockWidgetPluginGui("TestDock", DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Left, true, true, 200, 200, 100, 100))
            print("widget_parent", w.Parent and w.Parent.ClassName)
            "#
            .to_string(),
        ),
    );
    let tops = dom.root().children().to_vec();
    let mut bin = Vec::new();
    rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
    let file = dir.join("SampleTool.rbxm");
    std::fs::write(&file, &bin).unwrap();

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load_builtin_dir(&dir, None).into_iter().for_each(|r| { r.unwrap(); });
    frames(&mut h, &mut doc, 4);
    let out = lines(&mut h);
    assert!(has(&out, "bi 6"), "{out:#?}");
    assert!(has(&out, "name builtin_SampleTool.rbxm"), "{out:#?}");
    assert!(has(&out, "dm Edit true"), "{out:#?}");
    assert!(has(&out, "mdi MultipleDocumentInterfaceInstance Edit"), "{out:#?}");
    assert!(has(&out, "flag true true"), "{out:#?}");
    assert!(has(&out, "widget_parent RobloxPluginGuiService"), "{out:#?}");
    // Built-in widget under RobloxPluginGuiService must not dirty the place.
    assert!(!doc.dirty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_plugin_round2_apis_and_security_gates() {
    temp_data();
    let dir = std::env::temp_dir().join(format!("rustudio-builtin-r2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Script").with_name("Loader").with_property(
            "Source",
            r#"
            -- Actions component: CreateAsync returns { signal }, BindToChangedAsync & GetAsync defaults
            local actions = plugin:GetPluginComponent("Actions")
            local uri = { DataModel = "Standalone", PluginType = "Standalone", PluginId = "Test", Category = "Actions", ItemId = "DoThing" }
            local created = actions:CreateAsync({ Uri = uri, Text = "Do", Enabled = true }, false)
            assert(type(created) == "table" and typeof(created[1]) == "RBXScriptSignal", "CreateAsync array signal")
            local fired = 0
            created[1]:Connect(function() fired += 1 end)
            local ch = actions:BindToChangedAsync(uri)
            assert(typeof(ch) == "RBXScriptSignal", "BindToChangedAsync signal")
            local changed = 0
            ch:Connect(function() changed += 1 end)
            local got = actions:GetAsync({ { DataModel = "Edit", PluginId = "Studio", Category = "Actions", ItemId = "PreExisting" } })
            assert(got[1] and got[1].Checked == false and got[1].Enabled == true, "GetAsync default descriptor")
            actions:UpdateAsync({ { Uri = uri, Checked = true } })
            assert(changed == 1, "UpdateAsync fires BindToChangedAsync")

            -- Policy service (lowercase alias + canonical)
            local pps = game:GetService("PluginPolicyService")
            local tb = pps:getPluginPolicy("Toolbox")
            assert(type(tb) == "table" and tb.ShowRobloxCreatedAssets == false and tb.Enabled == true, "getPluginPolicy Toolbox")

            -- Built-in services & signals
            local gs = game:GetService("GuiService")
            assert(typeof(gs.Open9SliceEditor) == "RBXScriptSignal")
            assert(typeof(gs.OpenStyleEditor) == "RBXScriptSignal")
            local ss = game:GetService("StudioService")
            assert(typeof(ss.OnOpenGameSettings) == "RBXScriptSignal")
            assert(ss:GetStartupAssetId() == "")
            local pkg = game:GetService("PackageUIService")
            assert(typeof(pkg.OnOpenConvertToPackagePlugin) == "RBXScriptSignal")
            local pub = game:GetService("StudioPublishService")
            assert(pub ~= nil and typeof(pub.OnSaveOrPublishPlaceToRoblox) == "RBXScriptSignal")
            local ms = game:GetService("MaterialService")
            assert(typeof(ms.MaterialFillToolEnabledChanged) == "RBXScriptSignal")
            assert(ms:GetBaseMaterialOverride(Enum.Material.Grass) == "Grass")
            local cs = game:GetService("CollaboratorsService")
            assert(cs:GetSelectionHighlightsEnabled() == true)
            cs:ToggleSelectionHighlights()
            assert(cs:GetSelectionHighlightsEnabled() == false)

            -- Toolbar popup button
            local tbar = plugin:CreateToolbar("PopupBar")
            local pbtn = tbar:CreatePopupButton("Pop", "Tip", "rbxlocaltheme://GameSettings", "Pop")
            pbtn:SetDropdownActive(true)
            pbtn:SetDropdownActive(false)

            -- SecurityCapabilities global
            local caps = SecurityCapabilities.new(Enum.SecurityCapability.Basic, Enum.SecurityCapability.RunClientScript)
            assert(caps:Contains(Enum.SecurityCapability.Basic))
            caps:Remove(Enum.SecurityCapability.Basic)
            assert(not caps:Contains(Enum.SecurityCapability.Basic))
            caps:Add(Enum.SecurityCapability.Basic)
            assert(caps:Contains(Enum.SecurityCapability.Basic, Enum.SecurityCapability.RunClientScript))

            -- Plugin callback assignment (Toolbox drag)
            plugin.ProcessAssetInsertionDrag = function() return true end
            plugin.ProcessAssetInsertionDrop = function() return true end

            -- R15 HumanoidDescription creates standard scale NumberValues (UGCValidation)
            local desc = Instance.new("HumanoidDescription")
            local rig = game:GetService("Players"):CreateHumanoidModelFromDescription(desc, Enum.HumanoidRigType.R15)
            local hum = rig:FindFirstChildOfClass("Humanoid")
            assert(hum and hum:FindFirstChild("BodyTypeScale") and hum:FindFirstChild("BodyProportionScale"), "R15 scales")

            -- LocalizationTable FormatByKey cache + invalidation on SetEntryValue
            local lt = Instance.new("LocalizationTable")
            lt:SetEntryValue("k.hello", "Hello", "", "en-us", "Hello")
            local tr = lt:GetTranslator("en-us")
            assert(tr:FormatByKey("k.hello") == "Hello", "loc first read")
            lt:SetEntryValue("k.hello", "Hello", "", "en-us", "Updated")
            assert(tr:FormatByKey("k.hello") == "Updated", "loc cache invalidated")

            -- HeightmapImporterService validation + import (including rbxtemp:// generated image)
            local hmi = game:GetService("HeightmapImporterService")
            local okH, errH = hmi:IsValidHeightmap("")
            assert(okH == false and type(errH) == "string", "empty heightmap invalid")
            local okV, errV, wV, hV = hmi:IsValidHeightmap("rbxtemp://987654321")
            assert(okV == true and errV == "" and wV == 4 and hV == 4, "rbxtemp heightmap valid")
            local prevId, prevDiscard = hmi:GetHeightmapPreviewAsync("rbxtemp://987654321")
            assert(prevId == "rbxtemp://987654321" and prevDiscard == false, "heightmap preview")
            workspace.Terrain:Clear()
            hmi:ImportHeightmap(Region3.new(Vector3.new(-8, 0, -8), Vector3.new(8, 16, 8)), "rbxtemp://987654321", "", Enum.Material.Grass)
            assert(workspace.Terrain:CountCells() > 0, "heightmap import writes voxels")

            -- SetMaterialInTransformSubregion / ReplaceMaterialInTransformSubregion offset subregions
            workspace.Terrain:Clear()
            local cf = CFrame.new(0, 0, 0)
            local sz = Vector3.new(32, 16, 32)
            for ox = 0, 4, 4 do
                for oy = 0, 2, 2 do
                    for oz = 0, 4, 4 do
                        workspace.Terrain:SetMaterialInTransformSubregion(
                            cf, sz, Enum.Material.Grass,
                            Region3int16.new(Vector3int16.new(ox, oy, oz), Vector3int16.new(ox + 4, oy + 2, oz + 4))
                        )
                    end
                end
            end
            assert(workspace.Terrain:CountCells() == 256, "subregion fill count=" .. workspace.Terrain:CountCells())
            workspace.Terrain:ReplaceMaterialInTransformSubregion(
                cf, sz, Enum.Material.Grass, Enum.Material.Water,
                Region3int16.new(Vector3int16.new(0, 0, 0), Vector3int16.new(8, 4, 8))
            )
            local mats, _ = workspace.Terrain:ReadVoxels(Region3.new(Vector3.new(-16, -8, -16), Vector3.new(16, 8, 16)), 4)
            assert(mats[1][1][1] == Enum.Material.Water and mats[8][4][8] == Enum.Material.Water, "subregion replace all octants")

            -- FastInt defaults for Toolbox & TerrainEditor (Studio 0.748 values)
            assert(game:GetFastInt("ToolboxHomeViewInitialPageSize") == 30, "ToolboxHomeViewInitialPageSize")
            assert(game:GetFastInt("TerrainEditorMaxImportVolumeMegaVoxels") == 256, "TerrainEditorMaxImportVolumeMegaVoxels")
            assert(game:GetFastInt("SmoothTerrainMaxCppRegion") == 67108864, "SmoothTerrainMaxCppRegion")
            assert(game:GetFastInt("SmoothTerrainMaxLuaRegion") == 4194304, "SmoothTerrainMaxLuaRegion")

            -- GameSettings FastFlags (Studio 0.748): must override DefineFastFlag(..., false)
            game:DefineFastFlag("GameSettingsExperienceGuidelines", false)
            game:DefineFastFlag("PruneGameSettings", false)
            assert(game:GetFastFlag("GameSettingsExperienceGuidelines") == true, "GameSettingsExperienceGuidelines")
            assert(game:GetFastFlag("PruneGameSettings") == true, "PruneGameSettings")

            -- TerrainRegion:ApplyTransform & ApplyTransformSubregion + SetMaterialInTransform Air clear
            workspace.Terrain:Clear()
            workspace.Terrain:FillBlock(CFrame.new(0, 8, 0), Vector3.new(32, 16, 32), Enum.Material.Grass)
            assert(workspace.Terrain:CountCells() == 256, "fill 256")
            local copied = workspace.Terrain:CopyRegion(Region3int16.new(Vector3int16.new(-4, 0, -4), Vector3int16.new(3, 3, 3)))
            workspace.Terrain:SetMaterialInTransform(CFrame.new(0, 8, 0), Vector3.new(32, 16, 32), Enum.Material.Air)
            assert(workspace.Terrain:CountCells() == 0, "clear source to 0, got " .. workspace.Terrain:CountCells())
            workspace.Terrain:PasteRegion(copied, Vector3int16.new(4, 0, -4), false)
            assert(workspace.Terrain:CountCells() == 256, "moved 256, got " .. workspace.Terrain:CountCells())

            -- ApplyTransform 90 deg Y rotation on asymmetric 8x4x4 (Grass -X, Rock +X)
            workspace.Terrain:Clear()
            workspace.Terrain:FillBlock(CFrame.new(-8, 8, 0), Vector3.new(16, 16, 16), Enum.Material.Grass)
            workspace.Terrain:FillBlock(CFrame.new(8, 8, 0), Vector3.new(16, 16, 16), Enum.Material.Rock)
            local asym = workspace.Terrain:CopyRegion(Region3int16.new(Vector3int16.new(-4, 0, -2), Vector3int16.new(3, 3, 1)))
            local sub = asym:ApplyTransformSubregion(
                CFrame.Angles(0, math.pi / 2, 0),
                Vector3.new(32, 16, 16),
                Region3int16.new(Vector3int16.new(0, 0, 0), Vector3int16.new(4, 4, 4))
            )
            assert(sub.SizeInCells == Vector3.new(4, 4, 4), "sub size=" .. tostring(sub.SizeInCells))
            asym:ApplyTransform(CFrame.Angles(0, math.pi / 2, 0), Vector3.new(32, 16, 16))
            assert(asym.SizeInCells == Vector3.new(4, 4, 8), "rot90 size=" .. tostring(asym.SizeInCells))
            workspace.Terrain:Clear()
            workspace.Terrain:PasteRegion(asym, Vector3int16.new(0, 0, 0), false)
            assert(workspace.Terrain:CountCells() == 128, "rot90 cells=" .. workspace.Terrain:CountCells())

            local tc = game:GetService("TeamCreateService")
            tc:CloseGameIfUserDoesntHavePerms()

            print("r2_ok")
            "#
            .to_string(),
        ),
    );
    let tops = dom.root().children().to_vec();
    let mut bin = Vec::new();
    rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
    std::fs::write(dir.join("Round2Check.rbxm"), &bin).unwrap();

    // Register a tiny 4x4 white PNG under a plain `rbxtemp://<id>` (matching File:GetTemporaryId).
    let mut png_bytes = Vec::new();
    {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 255, 255, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
    }
    rustudio_core::assets::register_generated("rbxtemp://987654321", png_bytes);

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load_builtin_dir(&dir, None).into_iter().for_each(|r| { r.unwrap(); });
    // User plugin (identity 5) must NOT see StudioPublishService, ProcessAssetInsertionDrag, or HttpService:RequestInternal.
    h.load(source(
        "UserGate",
        r#"
        local ok_pub, pub = pcall(function() return game:GetService("StudioPublishService") end)
        local ok_cb = pcall(function() plugin.ProcessAssetInsertionDrag = function() end end)
        local ok_http = pcall(function() game:GetService("HttpService"):RequestInternal({ Url = "https://example.com" }) end)
        print("user_gate", ok_pub, pub == nil, ok_cb, ok_http)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 4);
    let out = lines(&mut h);
    assert!(has(&out, "r2_ok"), "{out:#?}");
    assert!(has(&out, "user_gate true true false false"), "{out:#?}");
    rustudio_core::assets::unregister_generated("rbxtemp://987654321");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deferred_builtin_plugins_load_on_first_use() {
    temp_data();
    let dir = std::env::temp_dir().join(format!("rustudio-lazy-builtin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let write_rbxm = |file: &str, code: &str| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(
            root,
            InstanceBuilder::new("Script")
                .with_name("Main")
                .with_property("Source", code.to_string()),
        );
        let tops = dom.root().children().to_vec();
        let mut bin = Vec::new();
        rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
        std::fs::write(dir.join(file), &bin).unwrap();
    };

    // 1) TagEditor-style: CreateDockWidgetPluginGuiAsync (InitialEnabled=false) then Click opens it.
    write_rbxm(
        "TagEditor.rbxm",
        r#"
        print("tag_loaded")
        local tb = plugin:CreateToolbar("tagEditorToolbar")
        local btn = tb:CreateButton("TagEditor", "", "")
        local w = plugin:CreateDockWidgetPluginGuiAsync("TagEditor", DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Right, false, false, 300, 400))
        btn.Click:Connect(function()
            w.Enabled = not w.Enabled
            print("tag_clicked", w.Enabled)
        end)
        "#,
    );

    // 2) Toolbox-style: InitialEnabled=true opens immediately on load; lazy click must NOT toggle it off.
    write_rbxm(
        "Toolbox.rbxm",
        r#"
        print("tb_loaded")
        local tb = plugin:CreateToolbar("luaToolboxToolbar")
        local btn = tb:CreateButton("luaToolboxButton", "Insert items from the toolbox", "")
        local w = plugin:CreateDockWidgetPluginGuiAsync("Toolbox", DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Left, true, false, 300, 400))
        btn.Click:Connect(function()
            w.Enabled = not w.Enabled
            print("tb_clicked", w.Enabled)
        end)
        "#,
    );

    // 3) PathEditor-style: wakes on PluginAction or selecting a Path2D.
    write_rbxm(
        "PathEditor.rbxm",
        r#"
        print("path_loaded")
        local act = plugin:CreatePluginAction("PathEditor_MoveTool", "Path2D Editor Select Mode", "Activate Select Mode")
        act.Triggered:Connect(function()
            print("path_triggered")
        end)
        "#,
    );

    // 4) LightGuides-style: wakes automatically when a Light is selected.
    write_rbxm(
        "LightGuides.rbxm",
        r#"
        print("light_loaded")
        "#,
    );

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load_builtin_dir(&dir, None).into_iter().for_each(|r| { r.unwrap(); });

    // Nothing runs yet; ribbon model already exposes deferred buttons & actions.
    frames(&mut h, &mut doc, 3);
    let out = lines(&mut h);
    assert!(out.is_empty(), "deferred plugins must not run at startup: {out:#?}");
    assert!(h.loaded().iter().all(|p| !p.running));
    let model = h.ui_model_for_edit(&doc);
    let tag_btn = model
        .groups
        .iter()
        .find(|g| g.name == "tagEditorToolbar")
        .and_then(|g| g.buttons.first())
        .expect("deferred TagEditor button")
        .r;
    let tb_btn = model
        .groups
        .iter()
        .find(|g| g.name == "luaToolboxToolbar")
        .and_then(|g| g.buttons.first())
        .expect("deferred Toolbox button")
        .r;
    let path_act = model
        .actions
        .iter()
        .find(|a| a.key == "builtin_PathEditor.rbxm_PathEditor_MoveTool")
        .expect("deferred PathEditor action")
        .r;

    // Clicking TagEditor materializes it and delivers Click after its async widget yields.
    h.trigger(Trigger::Fire(tag_btn, "Click"));
    frames(&mut h, &mut doc, 5);
    let out = lines(&mut h);
    assert!(has(&out, "tag_loaded"), "{out:#?}");
    assert!(has(&out, "tag_clicked true"), "{out:#?}");

    // Clicking Toolbox materializes it and leaves InitialEnabled=true open without toggling off.
    h.trigger(Trigger::Fire(tb_btn, "Click"));
    frames(&mut h, &mut doc, 5);
    let out = lines(&mut h);
    assert!(has(&out, "tb_loaded"), "{out:#?}");
    assert!(!out.iter().any(|l| l.starts_with("tb_clicked")), "must not toggle off InitialEnabled widget: {out:#?}");

    // Triggering PathEditor's deferred action materializes it and fires Triggered.
    h.trigger(Trigger::Fire(path_act, "Triggered"));
    frames(&mut h, &mut doc, 4);
    let out = lines(&mut h);
    assert!(has(&out, "path_loaded"), "{out:#?}");
    assert!(has(&out, "path_triggered"), "{out:#?}");

    // Selecting a PointLight automatically wakes LightGuides.
    let ws = doc.workspace().unwrap();
    let light = doc.dom.insert(ws, InstanceBuilder::new("PointLight").with_name("L"));
    doc.selection = vec![light];
    frames(&mut h, &mut doc, 3);
    let out = lines(&mut h);
    assert!(has(&out, "light_loaded"), "{out:#?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_tool_selector_registers_one_of_each_and_never_materializes_unchosen() {
    use rustudio_core::rustudio_settings::{BuiltinTool, BuiltinToolChoices, ToolImpl};

    temp_data();
    let dir = std::env::temp_dir().join(format!("rustudio-tool-selector-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let write_rbxm = |file: &str, tag: &str| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(
            root,
            InstanceBuilder::new("Script")
                .with_name("Main")
                .with_property("Source", format!("print(\"loaded:{tag}\")")),
        );
        let tops = dom.root().children().to_vec();
        let mut bin = Vec::new();
        rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
        std::fs::write(dir.join(file), &bin).unwrap();
    };

    for (file, tag) in [
        ("TagEditor.rbxm", "tag"),
        ("Toolbox.rbxm", "toolbox"),
        ("TerrainEditor.rbxm", "terrain"),
        ("TerrainPaletteEditor.rbxm", "terrain_palette"),
        ("SelectDragger.rbxm", "select"),
        ("MoveDragger.rbxm", "move"),
        ("RotateDragger.rbxm", "rotate"),
        ("ScaleDragger.rbxm", "scale"),
        ("ViewSelector.rbxm", "view_selector"),
        ("RigGenerator.rbxm", "rig"),
        ("MaterialPicker.rbxm", "material_picker"),
    ] {
        write_rbxm(file, tag);
    }

    let names = |h: &PluginHost| -> Vec<String> {
        let mut v: Vec<String> = h.loaded().into_iter().map(|p| p.name).collect();
        v.sort();
        v
    };

    // 1) Built-in plugins OFF: nothing loads, native dock keeps Toolbox, nothing promoted.
    {
        let mut doc = Document::new_place();
        let mut h = PluginHost::default();
        let choices = BuiltinToolChoices {
            plugins_enabled: false,
            toolbox: ToolImpl::Roblox,
            terrain_editor: ToolImpl::Roblox,
            draggers: ToolImpl::Roblox,
            view_selector: ToolImpl::Roblox,
            rig_builder: ToolImpl::Roblox,
            material_picker: ToolImpl::Roblox,
            animation_editor: ToolImpl::Roblox,
            ui_editor: ToolImpl::Roblox,
        };
        h.load_builtin_dir_with_choices(&dir, None, choices);
        frames(&mut h, &mut doc, 3);
        assert!(h.loaded().is_empty());
        assert!(lines(&mut h).is_empty());
        assert!(crate::app::default_dock_for(choices).find_tab(&crate::app::Tab::Toolbox).is_some());
        assert_eq!(ui_ribbon::promoted_builtin_tool("builtin_Toolbox.rbxm", choices), None);
        assert_eq!(ui_ribbon::promoted_builtin_tool("builtin_MaterialPicker.rbxm", choices), None);
    }

    // 2) Built-in plugins ON, default (all rustudio): only non-duplicated TagEditor registers.
    //    Unchosen duplicated plugins are absent and never materialize even if woken or triggered.
    {
        let mut doc = Document::new_place();
        let mut h = PluginHost::default();
        let choices = BuiltinToolChoices { plugins_enabled: true, ..Default::default() };
        h.load_builtin_dir_with_choices(&dir, None, choices);
        assert_eq!(names(&h), vec!["builtin_TagEditor.rbxm"]);
        let model = h.ui_model_for_edit(&doc);
        assert_eq!(model.groups.len(), 1);
        assert_eq!(model.groups[0].plugin_name, "builtin_TagEditor.rbxm");
        // Attempt to wake / trigger unchosen plugins: must do nothing and never load them.
        for stem in [
            "Toolbox",
            "TerrainEditor",
            "TerrainPaletteEditor",
            "SelectDragger",
            "MoveDragger",
            "RotateDragger",
            "ScaleDragger",
            "ViewSelector",
            "RigGenerator",
            "MaterialPicker",
        ] {
            assert!(h.wake_plugin_by_name(stem).is_none(), "unchosen {stem} must not exist");
        }
        h.trigger(Trigger::Button("luaToolboxToolbar".into(), "luaToolboxButton".into()));
        h.trigger(Trigger::Button("TerrainEditorLuaToolbarName".into(), "Editor".into()));
        h.trigger(Trigger::Button("Home".into(), "Select".into()));
        h.trigger(Trigger::Button("ViewSelector".into(), "ViewSelector".into()));
        h.trigger(Trigger::Button("Rig Generator".into(), "Generate Rig".into()));
        h.trigger(Trigger::Button("Edit".into(), "MaterialPicker".into()));
        frames(&mut h, &mut doc, 4);
        let out = lines(&mut h);
        assert!(!out.iter().any(|l| l.starts_with("loaded:")), "unchosen plugins must never materialize: {out:#?}");
        assert!(h.loaded().iter().all(|p| !p.running));
        assert!(crate::app::default_dock_for(choices).find_tab(&crate::app::Tab::Toolbox).is_some());
    }

    // 3) Each duplicated tool set to Roblox's registers only its plugin(s), promotes them out
    //    of the Plugins tab, and keeps every other duplicated plugin absent.
    let cases: &[(BuiltinTool, &[&str], &[&str])] = &[
        (BuiltinTool::Toolbox, &["builtin_TagEditor.rbxm", "builtin_Toolbox.rbxm"], &["builtin_Toolbox.rbxm"]),
        (
            BuiltinTool::TerrainEditor,
            &["builtin_TagEditor.rbxm", "builtin_TerrainEditor.rbxm", "builtin_TerrainPaletteEditor.rbxm"],
            &["builtin_TerrainEditor.rbxm"],
        ),
        (
            BuiltinTool::Draggers,
            &[
                "builtin_MoveDragger.rbxm",
                "builtin_RotateDragger.rbxm",
                "builtin_ScaleDragger.rbxm",
                "builtin_SelectDragger.rbxm",
                "builtin_TagEditor.rbxm",
            ],
            &[
                "builtin_MoveDragger.rbxm",
                "builtin_RotateDragger.rbxm",
                "builtin_ScaleDragger.rbxm",
                "builtin_SelectDragger.rbxm",
            ],
        ),
        (BuiltinTool::ViewSelector, &["builtin_TagEditor.rbxm", "builtin_ViewSelector.rbxm"], &["builtin_ViewSelector.rbxm"]),
        (BuiltinTool::RigBuilder, &["builtin_RigGenerator.rbxm", "builtin_TagEditor.rbxm"], &["builtin_RigGenerator.rbxm"]),
        (
            BuiltinTool::MaterialPicker,
            &["builtin_MaterialPicker.rbxm", "builtin_TagEditor.rbxm"],
            &["builtin_MaterialPicker.rbxm"],
        ),
    ];

    for &(tool, expected_loaded, expected_promoted) in cases {
        let mut choices = BuiltinToolChoices { plugins_enabled: true, ..Default::default() };
        match tool {
            BuiltinTool::Toolbox => choices.toolbox = ToolImpl::Roblox,
            BuiltinTool::TerrainEditor => choices.terrain_editor = ToolImpl::Roblox,
            BuiltinTool::Draggers => choices.draggers = ToolImpl::Roblox,
            BuiltinTool::ViewSelector => choices.view_selector = ToolImpl::Roblox,
            BuiltinTool::RigBuilder => choices.rig_builder = ToolImpl::Roblox,
            BuiltinTool::MaterialPicker => choices.material_picker = ToolImpl::Roblox,
            BuiltinTool::AnimationEditor => choices.animation_editor = ToolImpl::Roblox,
            BuiltinTool::UiEditor => choices.ui_editor = ToolImpl::Roblox,
        }
        let mut doc = Document::new_place();
        let mut h = PluginHost::default();
        h.load_builtin_dir_with_choices(&dir, None, choices);
        assert_eq!(names(&h), expected_loaded, "loaded plugins for {tool:?}");

        let model = h.ui_model_for_edit(&doc);
        let plugins_tab: Vec<&str> = model
            .groups
            .iter()
            .filter(|g| !ui_ribbon::is_builtin_plugin_group(&g.plugin_name))
            .map(|g| g.plugin_name.as_str())
            .collect();
        let mut promoted: Vec<&str> = model
            .groups
            .iter()
            .filter(|g| ui_ribbon::promoted_builtin_tool(&g.plugin_name, choices).is_some())
            .map(|g| g.plugin_name.as_str())
            .collect();
        promoted.sort();
        assert!(plugins_tab.is_empty(), "Plugins tab must hide all built-ins for {tool:?}: {plugins_tab:?}");
        assert_eq!(promoted, expected_promoted, "promoted groups for {tool:?}");

        // Native Toolbox tab is omitted from default dock only when Toolbox is Roblox's.
        let has_native_tb = crate::app::default_dock_for(choices).find_tab(&crate::app::Tab::Toolbox).is_some();
        assert_eq!(has_native_tb, tool != BuiltinTool::Toolbox);

        // Unchosen plugins still stay absent and unmaterialized after ticking.
        frames(&mut h, &mut doc, 2);
        assert!(lines(&mut h).is_empty(), "deferred plugins stay unmaterialized until used");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_plugins_stay_off_plugins_tab_and_have_studio_icons() {
    use super::builtin_lazy::{all_manifests, builtin_default_icon, DeferredStub};

    // Every built-in plugin manifest button must resolve to a non-empty Studio
    // icon URI so no blank diamond placeholders remain.
    let mut icon_uris = Vec::new();
    for m in all_manifests() {
        let plugin_name = format!("builtin_{}.rbxm", m.stem);
        assert!(ui_ribbon::is_builtin_plugin_group(&plugin_name));
        let stub = DeferredStub::new(PluginId(1), &plugin_name, m);
        for g in &stub.groups {
            for b in &g.buttons {
                assert!(
                    !b.icon.trim().is_empty(),
                    "built-in button {plugin_name} {}/{} has empty icon",
                    g.name,
                    b.id
                );
                assert!(
                    builtin_default_icon(&plugin_name, &g.name, &b.id).is_some(),
                    "built-in button {plugin_name} {}/{} missing from builtin_default_icon",
                    g.name,
                    b.id
                );
                icon_uris.push((plugin_name.clone(), g.name.clone(), b.id.clone(), b.icon.clone()));
            }
        }
    }
    assert!(icon_uris.len() >= 45, "expected all 46 built-in toolbar buttons, got {}", icon_uris.len());

    // User / cloud plugins stay on the Plugins tab; built-ins never do.
    assert!(!ui_ribbon::is_builtin_plugin_group("user_MyPlugin.lua"));
    assert!(!ui_ribbon::is_builtin_plugin_group("cloud_123456"));

    // On a machine with Studio SVG textures installed, every single built-in
    // icon URI must resolve to an existing PNG file on disk.
    let has_svg = rustudio_core::assets::resolve(
        "rbxasset://studio_svg_textures/Shared/Ribbon/Dark/Medium/RibbonToolbox.png",
        None,
    )
    .is_some_and(|p| p.is_file());
    if has_svg {
        let mut missing = Vec::new();
        for (p, tb, id, uri) in &icon_uris {
            let ok = rustudio_core::assets::resolve(uri, None).is_some_and(|path| path.is_file());
            if !ok {
                missing.push(format!("{p} {tb}/{id} -> {uri}"));
            }
        }
        assert!(missing.is_empty(), "unresolved built-in icons: {missing:#?}");
    }
}

#[test]
fn edit_sound_preview_syncs_dom_properties_and_edit_vm() {
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::{ustr, InstanceBuilder};
    use std::time::Duration;

    let dir = rustudio_core::assets::content_dir().join("sounds");
    let _ = std::fs::create_dir_all(&dir);
    // 0.30 s 16-bit mono WAV at 16 kHz.
    let n = 4800u32;
    let data_len = n * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&32000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let v: i16 = if (i / 16) % 2 == 0 { 3000 } else { -3000 };
        wav.extend_from_slice(&v.to_le_bytes());
    }
    let _ = std::fs::write(dir.join("app-edit-preview.wav"), &wav);
    let id = "rbxasset://sounds/app-edit-preview.wav".to_string();

    let mut game = rustudio_player::game::Game::new(None);
    let mut host = PluginHost::default();
    let _ = host.with_edit_vm(&mut game.doc, |_| ());

    let tick = |game: &mut rustudio_player::game::Game, host: &mut PluginHost| {
        let (cmds, seeks, listener) = host.take_edit_audio_requests();
        let ev = game.edit_audio_tick(cmds, seeks, listener);
        host.deliver_edit_audio_events(&mut game.doc, &ev);
        host.sync_edit_audio_to_vm(&game.edit_audio.lengths);
    };

    tick(&mut game, &mut host);
    let ws = game.doc.workspace().unwrap();
    let s = game.doc.insert(
        ws,
        InstanceBuilder::new("Sound")
            .with_name("Preview")
            .with_property("SoundId", Variant::ContentId(id.into()))
            .with_property("Looped", Variant::Bool(true)),
    );
    tick(&mut game, &mut host);
    assert!(game.edit_audio.is_loaded(s));
    assert!((game.edit_audio.time_length(s) - 0.30).abs() < 0.02);

    // Studio 0.748 parity: setting Playing=true in Edit updates flags without
    // starting audible audio or advancing TimePosition.
    game.doc
        .set_props("Set Playing", vec![(s, ustr("Playing"), Variant::Bool(true))], None);
    tick(&mut game, &mut host);
    std::thread::sleep(Duration::from_millis(60));
    tick(&mut game, &mut host);
    assert_eq!(game.edit_audio.playing_count(), 0);

    let (loaded, len, playing, paused, lua_tp): (bool, f64, bool, bool, f64) = host
        .with_edit_vm(&mut game.doc, |rt| {
            rt.lua
                .load("local s = workspace.Preview return s.IsLoaded, s.TimeLength, s.IsPlaying, s.IsPaused, s.TimePosition")
                .eval()
                .unwrap()
        })
        .unwrap();
    assert!(loaded && playing && !paused && (len - 0.30).abs() < 0.02 && lua_tp == 0.0);

    // Properties panel Preview plays audibly and advances preview_state while
    // remaining completely invisible to Sound properties and Edit Luau.
    game.doc
        .set_props("Clear Playing", vec![(s, ustr("Playing"), Variant::Bool(false))], None);
    game.doc.selection = vec![s];
    game.edit_audio_preview_toggle(s);
    std::thread::sleep(Duration::from_millis(80));
    tick(&mut game, &mut host);
    let (pv_playing, pv_pos, pv_len) = game.edit_audio.preview_state(s);
    assert!(pv_playing && pv_pos > 0.02 && (pv_len - 0.30).abs() < 0.02);

    let (lua_pl, lua_ip, lua_pa, lua_tp2): (bool, bool, bool, f64) = host
        .with_edit_vm(&mut game.doc, |rt| {
            rt.lua
                .load("local s = workspace.Preview return s.Playing, s.IsPlaying, s.IsPaused, s.TimePosition")
                .eval()
                .unwrap()
        })
        .unwrap();
    assert!(!lua_pl && !lua_ip && lua_pa && lua_tp2 == 0.0);

    // Stopping Edit preview (e.g. entering Play) stops audio and resets preview thumb.
    game.edit_audio.stop_playback();
    host.stop_edit_audio_vm_state();
    assert_eq!(game.edit_audio.playing_count(), 0);
    assert_eq!(game.edit_audio.preview_state(s).0, false);
}

#[test]
fn sound_and_audio_player_props_layout_matches_studio() {
    let sound_asset = crate::props_layout::rows("Sound", false)
        .into_iter()
        .find(|c| c.name == "Asset")
        .map(|c| {
            c.rows
                .into_iter()
                .filter_map(|r| match r {
                    crate::props_layout::Row::Prop(n, _) => Some(n),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
    if let Some(rows) = sound_asset {
        assert!(rows.contains(&"AudioContent".to_string()), "got {rows:?}");
        assert!(!rows.contains(&"SoundId".to_string()), "SoundId should be hidden: {rows:?}");
        assert!(rows.contains(&"IsLoaded".to_string()), "got {rows:?}");
        assert!(rows.contains(&"TimeLength".to_string()), "got {rows:?}");
    }
    let ap_asset = crate::props_layout::rows("AudioPlayer", false)
        .into_iter()
        .find(|c| c.name == "Asset")
        .map(|c| {
            c.rows
                .into_iter()
                .filter_map(|r| match r {
                    crate::props_layout::Row::Prop(n, _) => Some(n),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
    if let Some(rows) = ap_asset {
        assert!(rows.contains(&"AudioContent".to_string()), "got {rows:?}");
        assert!(!rows.contains(&"Asset".to_string()), "Asset should be hidden: {rows:?}");
        assert!(rows.contains(&"IsReady".to_string()), "got {rows:?}");
        assert!(rows.contains(&"TimeLength".to_string()), "got {rows:?}");
    }
}

#[test]
fn native_plugin_suite_register_toggle_swap_and_unload() {
    use crate::anim_editor::host::{AnimationEditorPlugin, CAPABILITY, PLUGIN_ID};
    use rustudio_core::rustudio_settings::{BuiltinToolChoices, ToolImpl};

    let mut host = PluginHost::default();
    super::native::register_default_suite(host.native_mut());
    assert!(host.native().has_factory(PLUGIN_ID));

    // Default choices load AnimationEditorPlugin as a modular native plugin
    // without starting a Luau EditVm.
    let choices = BuiltinToolChoices::default();
    host.sync_native_builtins(choices, None);
    assert!(host.native().is_loaded(PLUGIN_ID));
    assert!(host.edit_lua().is_none(), "native plugins must not boot the Luau VM");
    assert!(host.native_plugin::<AnimationEditorPlugin>(PLUGIN_ID).is_some());
    assert!(host.native().find_by_capability(CAPABILITY).is_some());
    assert!(host.loaded().iter().any(|p| p.name == PLUGIN_ID && p.running));

    // Toggle widget open / close cleanly.
    assert_eq!(host.native_mut().toggle_widget(PLUGIN_ID), Some(true));
    assert_eq!(host.native().widget_views()[0].want_open, true);
    assert_eq!(host.native_mut().toggle_widget(PLUGIN_ID), Some(false));
    assert_eq!(host.native().widget_views()[0].want_open, false);

    // Switching BuiltinTool::AnimationEditor to Roblox unloads the native plugin.
    let roblox_choices = BuiltinToolChoices {
        plugins_enabled: true,
        animation_editor: ToolImpl::Roblox,
        ..Default::default()
    };
    host.sync_native_builtins(roblox_choices, None);
    assert!(!host.native().is_loaded(PLUGIN_ID));
    assert!(host.native().find_by_capability(CAPABILITY).is_none());

    // Switching back re-instantiates it cleanly.
    host.sync_native_builtins(choices, None);
    assert!(host.native().is_loaded(PLUGIN_ID));

    // Can be unregistered/removed from the suite completely.
    assert!(host.native_mut().unregister_factory(PLUGIN_ID, None));
    assert!(!host.native().is_loaded(PLUGIN_ID));
    assert!(!host.native().has_factory(PLUGIN_ID));
}

#[test]
fn bundled_luau_directory_plugin_loads_with_shared_packages() {
    let dir = std::env::temp_dir().join(format!("rustudio_bundled_suite_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkgs = dir.join("_packages");
    let plug = dir.join("QuickTool");
    std::fs::create_dir_all(&pkgs).unwrap();
    std::fs::create_dir_all(&plug).unwrap();

    // Shared package (e.g. Vide) mounted at script.Parent.Packages.<Name>
    std::fs::write(
        pkgs.join("Vide.luau"),
        "return { version = 'vide-test-1' }\n",
    )
    .unwrap();
    // Helper ModuleScript inside the plugin directory
    std::fs::write(
        plug.join("Helper.luau"),
        "return function(v) return 'helper:' .. v end\n",
    )
    .unwrap();
    // Entry Script
    std::fs::write(
        plug.join("init.server.luau"),
        r#"
local Vide = require(script.Parent.Packages.Vide)
local Helper = require(script.Parent.Helper)
print("BUNDLED_OK:" .. Helper(Vide.version) .. ":" .. plugin.Name)
local tb = plugin:CreateToolbar("QuickTool")
tb:CreateButton("open", "Open", "")
"#,
    )
    .unwrap();

    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    let res = host.load_bundled_dir(&dir);
    assert_eq!(res.len(), 1);
    assert!(res[0].is_ok(), "load failed: {:?}", res[0]);
    frames(&mut host, &mut doc, 3);

    let out = lines(&mut host);
    assert!(
        out.iter().any(|l| l.contains("BUNDLED_OK:helper:vide-test-1:rustudio_QuickTool")),
        "unexpected output: {out:?}"
    );
    assert!(ui_ribbon::is_builtin_plugin_group("rustudio_QuickTool"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bundled_vide_and_studio_theme_run_reactively_in_plugin_host() {
    let dir = std::env::temp_dir().join(format!("rustudio_vide_suite_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkgs = dir.join("_packages");
    let plug = dir.join("VideProbe");
    std::fs::create_dir_all(&pkgs).unwrap();
    std::fs::create_dir_all(&plug).unwrap();

    // Copy the actual shipped Vide.luau and StudioTheme.luau packages!
    let repo_pkgs = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("plugins")
        .join("_packages");
    std::fs::copy(repo_pkgs.join("Vide.luau"), pkgs.join("Vide.luau")).unwrap();
    std::fs::copy(repo_pkgs.join("StudioTheme.luau"), pkgs.join("StudioTheme.luau")).unwrap();

    std::fs::write(
        plug.join("init.server.luau"),
        r#"
local Vide = require(script.Parent.Packages.Vide)
local StudioTheme = require(script.Parent.Packages.StudioTheme)

local count = Vide.source(0)
local doubled = Vide.derive(function() return count() * 2 end)
local shown = Vide.source(true)

local container = Instance.new("Folder")
local labelRef
local unmount = Vide.mount(function()
    return Vide.create "Frame" {
        Name = "Root",
        BackgroundColor3 = StudioTheme.color(Enum.StudioStyleGuideColor.MainBackground),
        {
            Vide.create "TextLabel" {
                Name = "Counter",
                Text = function() return string.format("n=%d,2n=%d", count(), doubled()) end,
                Vide.action(function(inst) labelRef = inst end),
            },
            Vide.show(shown, function()
                return Vide.create "TextLabel" { Name = "Badge", Text = "ON" }
            end),
        },
    }
end, container)

local root = container:FindFirstChild("Root")
local t0 = labelRef and labelRef.Text or "nil"
local bg0 = root and root.BackgroundColor3
local hasBadge0 = root and root:FindFirstChild("Badge") ~= nil

count(3)
local t1 = labelRef and labelRef.Text or "nil"

shown(false)
local hasBadge1 = root and root:FindFirstChild("Badge") ~= nil

unmount()
local rootAfter = container:FindFirstChild("Root")

print(string.format(
    "VIDE_OK:%s|%s|badge=%s->%s|bg=%s|unmounted=%s",
    t0,
    t1,
    tostring(hasBadge0),
    tostring(hasBadge1),
    tostring(bg0 ~= nil),
    tostring(rootAfter == nil)
))
"#,
    )
    .unwrap();

    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    let res = host.load_bundled_dir(&dir);
    assert_eq!(res.len(), 1);
    assert!(res[0].is_ok(), "load failed: {:?}", res[0]);
    frames(&mut host, &mut doc, 3);

    let out = lines(&mut host);
    assert!(
        out.iter()
            .any(|l| l.contains("VIDE_OK:n=0,2n=0|n=3,2n=6|badge=true->false|bg=true|unmounted=true")),
        "unexpected Vide output: {out:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn suite_disable_persists_and_survives_sync_builtin_choices() {
    use crate::anim_editor::host::PLUGIN_ID;
    use rustudio_core::rustudio_settings::BuiltinToolChoices;

    let prefs_path = std::env::temp_dir().join(format!("rustudio_suite_prefs_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&prefs_path);

    let mut host = PluginHost::default();
    host.native_mut().attach_prefs_file(prefs_path.clone());
    super::native::register_default_suite(host.native_mut());
    host.sync_native_builtins(BuiltinToolChoices::default(), None);
    assert!(host.native().is_loaded(PLUGIN_ID));

    // Disable via Built-in Suite toggle -> unloads and persists to JSON.
    host.native_mut().set_suite_enabled_pref(PLUGIN_ID, false);
    host.sync_native_builtins(BuiltinToolChoices::default(), None);
    assert!(!host.native().is_loaded(PLUGIN_ID));

    // A fresh PluginHost reading the same prefs file keeps it disabled!
    let mut host2 = PluginHost::default();
    host2.native_mut().attach_prefs_file(prefs_path.clone());
    super::native::register_default_suite(host2.native_mut());
    host2.sync_native_builtins(BuiltinToolChoices::default(), None);
    assert!(!host2.native().is_loaded(PLUGIN_ID));

    // Re-enabling loads it immediately again.
    host2.native_mut().set_suite_enabled_pref(PLUGIN_ID, true);
    host2.sync_native_builtins(BuiltinToolChoices::default(), None);
    assert!(host2.native().is_loaded(PLUGIN_ID));

    let _ = std::fs::remove_file(&prefs_path);
}

#[test]
fn all_nine_rust_builtin_suite_plugins_register_toggle_and_coordinate_with_choices() {
    use super::builtin_suite;
    use rustudio_core::rustudio_settings::{BuiltinToolChoices, ToolImpl};

    let mut host = PluginHost::default();
    super::native::register_default_suite(host.native_mut());

    let expected = [
        crate::anim_editor::host::PLUGIN_ID,
        crate::bee_animate::host::PLUGIN_ID,
        crate::command_bar::PLUGIN_ID,
        builtin_suite::TOOLBOX_ID,
        builtin_suite::TERRAIN_EDITOR_ID,
        builtin_suite::ASSET_MANAGER_ID,
        builtin_suite::RIG_BUILDER_ID,
        builtin_suite::VIEW_SELECTOR_ID,
        builtin_suite::MATERIAL_PICKER_ID,
        builtin_suite::DRAGGERS_ID,
        builtin_suite::UI_EDITOR_ID,
    ];
    let registered: Vec<&str> = host.native().registered().map(|m| m.id).collect();
    assert_eq!(registered.len(), expected.len(), "expected all 11 native Rust suite plugins");
    for id in expected {
        assert!(host.native().has_factory(id), "missing factory for {id}");
    }

    // Default choices load all 9 without starting a Luau EditVm.
    host.sync_native_builtins(BuiltinToolChoices::default(), None);
    assert!(host.edit_lua().is_none());
    for id in expected {
        assert!(host.native().is_loaded(id), "{id} should be loaded by default");
    }

    // Disabling each plugin via suite toggle unloads only that plugin.
    for id in builtin_suite::ALL_IDS {
        host.native_mut().set_suite_enabled_pref(id, false);
        host.sync_native_builtins(BuiltinToolChoices::default(), None);
        assert!(!host.native().is_loaded(id), "{id} should unload when disabled");
        host.native_mut().set_suite_enabled_pref(id, true);
        host.sync_native_builtins(BuiltinToolChoices::default(), None);
        assert!(host.native().is_loaded(id), "{id} should reload when re-enabled");
    }

    // Switching all Roblox-backed BuiltinTools to Roblox unloads the 8
    // duplicated native Rust tools while keeping Command Bar & Asset Manager.
    let all_roblox = BuiltinToolChoices {
        plugins_enabled: true,
        toolbox: ToolImpl::Roblox,
        terrain_editor: ToolImpl::Roblox,
        draggers: ToolImpl::Roblox,
        view_selector: ToolImpl::Roblox,
        rig_builder: ToolImpl::Roblox,
        material_picker: ToolImpl::Roblox,
        animation_editor: ToolImpl::Roblox,
        ui_editor: ToolImpl::Roblox,
    };
    host.sync_native_builtins(all_roblox, None);
    for id in [
        crate::anim_editor::host::PLUGIN_ID,
        builtin_suite::TOOLBOX_ID,
        builtin_suite::TERRAIN_EDITOR_ID,
        builtin_suite::RIG_BUILDER_ID,
        builtin_suite::VIEW_SELECTOR_ID,
        builtin_suite::MATERIAL_PICKER_ID,
        builtin_suite::DRAGGERS_ID,
        builtin_suite::UI_EDITOR_ID,
    ] {
        assert!(!host.native().is_loaded(id), "{id} should unload when switched to Roblox");
    }
    assert!(host.native().is_loaded(crate::command_bar::PLUGIN_ID));
    assert!(host.native().is_loaded(builtin_suite::ASSET_MANAGER_ID));
}

#[test]
fn bundled_vide_tag_editor_mounts_reacts_and_unmounts_cleanly() {
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::InstanceBuilder;

    let suite_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins");
    assert!(
        suite_dir.join("TagEditor").join("init.server.luau").is_file(),
        "expected shipped TagEditor Vide plugin in {}",
        suite_dir.display()
    );

    let mut doc = Document::new_place();
    let ws = doc.workspace().expect("workspace");
    // Pre-populate a tagged part in Workspace so Tag Editor renders live data.
    let part = doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("TaggedBlock")
            .with_property("Tags", Variant::Tags(vec!["Interactable".into(), "SpawnZone".into()].into())),
    );
    doc.selection = vec![part];

    let mut host = PluginHost::default();
    let results = host.load_bundled_dir(&suite_dir);
    assert!(!results.is_empty(), "expected at least TagEditor bundled plugin");
    for r in &results {
        assert!(r.is_ok(), "bundled plugin failed to load: {r:?}");
    }
    frames(&mut host, &mut doc, 5);

    // Zero runtime errors from loading TagEditor.
    let loaded = host.loaded();
    let te = loaded
        .iter()
        .find(|p| p.name == "rustudio_TagEditor")
        .expect("rustudio_TagEditor should be loaded");
    assert!(te.running, "TagEditor should be running");
    assert!(te.errors.is_empty(), "TagEditor had startup errors: {:?}", te.errors);

    // Toolbar button exists and is initially inactive; widget starts closed & unmounted (0 children).
    let model = host.ui_model_for_edit(&doc);
    let btn = model
        .groups
        .iter()
        .find(|g| g.plugin_name == "rustudio_TagEditor")
        .and_then(|g| g.buttons.first())
        .expect("TagEditor toolbar button");
    assert_eq!(btn.id, "tag_editor");
    assert!(!btn.active);

    let widget_ref = host
        .ui_items()
        .into_iter()
        .find_map(|u| match u.kind {
            super::UiKind::DockWidget { ref id, .. } if id == "TagEditor" => Some(u.r),
            _ => None,
        })
        .expect("TagEditor DockWidgetPluginGui");
    assert_eq!(
        doc.dom.get_by_ref(widget_ref).map(|i| i.children().len()),
        Some(0),
        "lazy TagEditor widget must mount 0 GUI instances while closed"
    );

    // Click the button -> widget opens and mounts Vide UI with rows for both tags.
    host.trigger(super::Trigger::Fire(btn.r, "Click"));
    frames(&mut host, &mut doc, 4);
    assert_eq!(
        doc.prop(widget_ref, "Enabled"),
        Some(Variant::Bool(true)),
        "clicking TagEditor button should open widget"
    );
    let root = doc
        .dom
        .get_by_ref(widget_ref)
        .and_then(|w| w.children().first().copied())
        .expect("mounted TagEditorRoot Frame");
    assert_eq!(doc.dom.get_by_ref(root).map(|i| i.name.as_str()), Some("TagEditorRoot"));

    let tag_list = doc.find_named(root, "TagList").expect("TagList ScrollingFrame");
    let row_interactable = doc.find_named(tag_list, "Row_Interactable")
        .unwrap_or_else(|| panic!("Row_Interactable missing; logs={:?}", host.take_log()));
    let row_spawn = doc.find_named(tag_list, "Row_SpawnZone").expect("Row_SpawnZone");
    let chk = doc.find_named(row_interactable, "Checkbox").expect("Checkbox");
    assert_eq!(
        doc.prop(chk, "Text"),
        Some(Variant::String("✔".into())),
        "selected tagged part should show checked state"
    );
    let badge = doc.find_named(row_spawn, "CountBadge").expect("CountBadge");
    assert_eq!(doc.prop(badge, "Text"), Some(Variant::String("1".into())));

    // Clicking the checkbox removes the tag from the selected part!
    host.trigger(super::Trigger::Fire(chk, "Activated"));
    frames(&mut host, &mut doc, 3);
    let logs = host.take_log();
    assert_eq!(
        doc.prop(chk, "Text"),
        Some(Variant::String("".into())),
        "clicking Checkbox should uncheck and remove tag from selection (part tags={:?}, logs={logs:?})",
        doc.prop(part, "Tags"),
    );
    assert_eq!(
        doc.prop(doc.find_named(row_interactable, "CountBadge").unwrap(), "Text"),
        Some(Variant::String("0".into()))
    );

    // Closing the widget tears down the entire Vide tree (0 leftover GUI children).
    host.trigger(super::Trigger::Fire(btn.r, "Click"));
    frames(&mut host, &mut doc, 3);
    assert_eq!(doc.prop(widget_ref, "Enabled"), Some(Variant::Bool(false)));
    assert_eq!(
        doc.dom.get_by_ref(widget_ref).map(|i| i.children().len()),
        Some(0),
        "closing TagEditor widget must unmount all GUI instances cleanly"
    );
}

#[test]
fn bundled_vide_suite_plugins_load_act_and_unmount_cleanly() {
    use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    let suite_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins");
    let mut doc = Document::new_place();
    let ws = doc.workspace().expect("workspace");

    // Two parts at different X positions for AlignmentTool.
    let p1 = doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("PartA")
            .with_property("Size", Variant::Vector3(Vector3::new(4.0, 2.0, 2.0)))
            .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 5.0, 0.0), Matrix3::identity()))),
    );
    let p2 = doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("PartB")
            .with_property("Size", Variant::Vector3(Vector3::new(4.0, 2.0, 2.0)))
            .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(10.0, 5.0, 0.0), Matrix3::identity()))),
    );
    // One Sound for AudioDiscovery.
    let _snd = doc.dom.insert(
        ws,
        InstanceBuilder::new("Sound")
            .with_name("WindLoop")
            .with_property("SoundId", Variant::String("rbxassetid://1848354536".into())),
    );
    doc.selection = vec![p1, p2];

    let mut host = PluginHost::default();
    let res = host.load_bundled_dir(&suite_dir);
    assert!(res.len() >= 5, "expected at least 5 Vide suite plugins, got {}", res.len());
    for r in &res {
        assert!(r.is_ok(), "bundled plugin failed to load: {r:?}");
    }
    frames(&mut host, &mut doc, 6);

    for name in [
        "rustudio_AlignmentTool",
        "rustudio_AudioDiscovery",
        "rustudio_CollisionGroups",
        "rustudio_TagEditor",
        "rustudio_WindControl",
    ] {
        let info = host
            .loaded()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("expected {name} to be loaded"));
        assert!(info.running, "{name} should be running");
        assert!(info.errors.is_empty(), "{name} had startup errors: {:?}", info.errors);
    }

    let model = host.ui_model_for_edit(&doc);
    let btn_of = |plugin_name: &str| {
        model
            .groups
            .iter()
            .find(|g| g.plugin_name == plugin_name)
            .and_then(|g| g.buttons.first())
            .unwrap_or_else(|| panic!("missing button for {plugin_name}"))
            .r
    };
    let ui_items = host.ui_items();
    let widget_of = |wid: &str| {
        ui_items
            .iter()
            .find_map(|u| match u.kind {
                super::UiKind::DockWidget { ref id, .. } if id == wid => Some(u.r),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing widget {wid}"))
    };

    // 1) AlignmentTool: open, click Align (default Center + X) -> both parts move to X = 5.0!
    let align_btn = btn_of("rustudio_AlignmentTool");
    let align_w = widget_of("AlignmentTool");
    assert_eq!(doc.dom.get_by_ref(align_w).map(|i| i.children().len()), Some(0));
    host.trigger(super::Trigger::Fire(align_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let align_go = doc.find_named(align_w, "AlignButton").expect("AlignButton");
    host.trigger(super::Trigger::Fire(align_go, "Activated"));
    frames(&mut host, &mut doc, 3);
    let x1 = match doc.prop(p1, "CFrame") {
        Some(Variant::CFrame(cf)) => cf.position.x,
        other => panic!("unexpected p1 CFrame: {other:?}"),
    };
    let x2 = match doc.prop(p2, "CFrame") {
        Some(Variant::CFrame(cf)) => cf.position.x,
        other => panic!("unexpected p2 CFrame: {other:?}"),
    };
    assert!((x1 - 5.0).abs() < 0.01 && (x2 - 5.0).abs() < 0.01, "expected aligned X=5.0, got {x1}, {x2}");
    host.trigger(super::Trigger::Fire(align_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(align_w).map(|i| i.children().len()), Some(0));

    // 2) WindControl: open (mounts CoreGui ScreenGui overlay!), verify GlobalWind HUD & unmount cleanly.
    let wind_btn = btn_of("rustudio_WindControl");
    let core_gui = doc.find_child(doc.dom.root_ref(), "CoreGui").expect("CoreGui");
    assert!(doc.find_named(core_gui, "RustudioWindControlGui").is_none());
    host.trigger(super::Trigger::Fire(wind_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let wind_gui = doc.find_named(core_gui, "RustudioWindControlGui").expect("CoreGui WindControl HUD");
    let val_disp = doc.find_named(wind_gui, "ValueDisplay").expect("ValueDisplay");
    assert_eq!(doc.prop(val_disp, "Text"), Some(Variant::String("0.0 sps".into())));
    host.trigger(super::Trigger::Fire(wind_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert!(doc.find_named(core_gui, "RustudioWindControlGui").is_none());

    // 3) CollisionGroups: open, click Default row -> verify Default checkbox renders & toggles cleanly!
    let cg_btn = btn_of("rustudio_CollisionGroups");
    let cg_w = widget_of("CollisionGroups");
    host.trigger(super::Trigger::Fire(cg_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let sel_def = doc.find_named(cg_w, "SelectGroup_Default").expect("SelectGroup_Default");
    host.trigger(super::Trigger::Fire(sel_def, "Activated"));
    frames(&mut host, &mut doc, 3);
    let def_toggle = doc.find_named(cg_w, "Toggle_Default").expect("Toggle_Default");
    assert_eq!(doc.prop(def_toggle, "Text"), Some(Variant::String("✔".into())));
    host.trigger(super::Trigger::Fire(def_toggle, "Activated"));
    frames(&mut host, &mut doc, 3);
    assert_eq!(doc.prop(def_toggle, "Text"), Some(Variant::String("".into())));
    host.trigger(super::Trigger::Fire(cg_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(cg_w).map(|i| i.children().len()), Some(0));

    // 4) AudioDiscovery: open, verify WindLoop row renders with its SoundId!
    let ad_btn = btn_of("rustudio_AudioDiscovery");
    let ad_w = widget_of("AudioDiscovery");
    host.trigger(super::Trigger::Fire(ad_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let row = doc.find_named(ad_w, "Audio_WindLoop").expect("Audio_WindLoop");
    let id_lbl = doc.find_named(row, "AssetIdLabel").expect("AssetIdLabel");
    assert_eq!(
        doc.prop(id_lbl, "Text"),
        Some(Variant::String("rbxassetid://1848354536".into()))
    );
    host.trigger(super::Trigger::Fire(ad_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(ad_w).map(|i| i.children().len()), Some(0));

    // Verify the remaining 12 Vide plugins also loaded with zero errors,
    // exercise their core actions, and unmount cleanly!
    for name in [
        "rustudio_MaterialManager",
        "rustudio_PivotEditor",
        "rustudio_StyleEditor",
        "rustudio_LocalizationTools",
        "rustudio_FindInPlace",
        "rustudio_ObjectBrowser",
        "rustudio_9SliceEditor",
        "rustudio_PathEditor",
        "rustudio_TextureViewer",
        "rustudio_PlayerEmulator",
        "rustudio_EventEmulator",
        "rustudio_ForceVisualizationControl",
    ] {
        let info = host
            .loaded()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("expected {name} to be loaded"));
        assert!(info.running, "{name} should be running");
        assert!(info.errors.is_empty(), "{name} had startup errors: {:?}", info.errors);
    }

    // 5) MaterialManager: open, click CreateVariantBtn -> inserts MaterialVariant under MaterialService.
    let mm_btn = btn_of("rustudio_MaterialManager");
    let mm_w = widget_of("MaterialManager");
    host.trigger(super::Trigger::Fire(mm_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let create_var = doc.find_named(mm_w, "CreateVariantBtn").expect("CreateVariantBtn");
    host.trigger(super::Trigger::Fire(create_var, "Activated"));
    frames(&mut host, &mut doc, 3);
    let ms = doc.find_child(doc.dom.root_ref(), "MaterialService").expect("MaterialService");
    assert!(
        doc.dom.get_by_ref(ms).unwrap().children().iter().any(|c| doc.class_of(*c).as_deref() == Some("MaterialVariant")),
        "MaterialManager should create a MaterialVariant under MaterialService"
    );
    host.trigger(super::Trigger::Fire(mm_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(mm_w).map(|i| i.children().len()), Some(0));

    // 6) PivotEditor: open, click SnapBottom -> sets PartA PivotOffset.Y = -1.0, then ResetPivotBtn resets to 0.
    doc.selection = vec![p1, p2];
    frames(&mut host, &mut doc, 2);
    let piv_btn = btn_of("rustudio_PivotEditor");
    let piv_w = widget_of("PivotEditor");
    host.trigger(super::Trigger::Fire(piv_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let snap_bot = doc.find_named(piv_w, "SnapBottom").expect("SnapBottom");
    host.trigger(super::Trigger::Fire(snap_bot, "Activated"));
    frames(&mut host, &mut doc, 3);
    let py = match doc.prop(p1, "PivotOffset") {
        Some(Variant::CFrame(cf)) => cf.position.y,
        other => panic!("unexpected PivotOffset after SnapBottom: {other:?}"),
    };
    assert!((py - (-1.0)).abs() < 0.01, "expected SnapBottom PivotOffset.Y=-1.0, got {py}");
    let reset_piv = doc.find_named(piv_w, "ResetPivotBtn").expect("ResetPivotBtn");
    host.trigger(super::Trigger::Fire(reset_piv, "Activated"));
    frames(&mut host, &mut doc, 3);
    let py2 = match doc.prop(p1, "PivotOffset") {
        Some(Variant::CFrame(cf)) => cf.position.y,
        other => panic!("unexpected PivotOffset after Reset: {other:?}"),
    };
    assert!(py2.abs() < 0.01, "expected Reset PivotOffset.Y=0.0, got {py2}");
    host.trigger(super::Trigger::Fire(piv_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(piv_w).map(|i| i.children().len()), Some(0));

    // 7) StyleEditor: open, click NewSheetBtn + AddRuleBtn -> creates StyleSheet + StyleRule.
    let se_btn = btn_of("rustudio_StyleEditor");
    let se_w = widget_of("StyleEditor");
    host.trigger(super::Trigger::Fire(se_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let new_sheet = doc.find_named(se_w, "NewSheetBtn").expect("NewSheetBtn");
    host.trigger(super::Trigger::Fire(new_sheet, "Activated"));
    frames(&mut host, &mut doc, 3);
    let add_rule = doc.find_named(se_w, "AddRuleBtn").expect("AddRuleBtn");
    host.trigger(super::Trigger::Fire(add_rule, "Activated"));
    frames(&mut host, &mut doc, 3);
    let rs = doc.find_child(doc.dom.root_ref(), "ReplicatedStorage").expect("ReplicatedStorage");
    assert!(
        doc.dom.descendants_of(rs).any(|i| i.class == "StyleRule"),
        "StyleEditor should create StyleSheet + StyleRule under ReplicatedStorage"
    );
    host.trigger(super::Trigger::Fire(se_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(se_w).map(|i| i.children().len()), Some(0));

    // 8) LocalizationTools: open, click NewTableBtn -> creates LocalizationTable under LocalizationService.
    let loc_btn = btn_of("rustudio_LocalizationTools");
    let loc_w = widget_of("LocalizationTools");
    host.trigger(super::Trigger::Fire(loc_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let new_tbl = doc.find_named(loc_w, "NewTableBtn").expect("NewTableBtn");
    host.trigger(super::Trigger::Fire(new_tbl, "Activated"));
    frames(&mut host, &mut doc, 3);
    let ls = doc.find_child(doc.dom.root_ref(), "LocalizationService").expect("LocalizationService");
    assert!(
        doc.dom.descendants_of(ls).any(|i| i.class == "LocalizationTable"),
        "LocalizationTools should create LocalizationTable under LocalizationService"
    );
    host.trigger(super::Trigger::Fire(loc_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(loc_w).map(|i| i.children().len()), Some(0));

    // 9) FindInPlace: open, verify root mounts and unmounts cleanly.
    let fip_btn = btn_of("rustudio_FindInPlace");
    let fip_w = widget_of("FindInPlace");
    host.trigger(super::Trigger::Fire(fip_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    assert!(doc.find_named(fip_w, "FindInput").is_some());
    host.trigger(super::Trigger::Fire(fip_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(fip_w).map(|i| i.children().len()), Some(0));

    // 10) ObjectBrowser: open, verify live Enum list populates and unmounts cleanly.
    let ob_btn = btn_of("rustudio_ObjectBrowser");
    let ob_w = widget_of("ObjectBrowser");
    host.trigger(super::Trigger::Fire(ob_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let enum_list = doc.find_named(ob_w, "EnumList").expect("EnumList");
    assert!(
        doc.dom.get_by_ref(enum_list).map(|i| i.children().len()).unwrap_or(0) > 10,
        "ObjectBrowser should list live Studio Enums"
    );
    host.trigger(super::Trigger::Fire(ob_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(ob_w).map(|i| i.children().len()), Some(0));

    // 11) 9SliceEditor: select an ImageLabel, open, apply "16 px" preset -> updates SliceCenter, then Revert restores it.
    let starter_gui = doc.find_child(doc.dom.root_ref(), "StarterGui").expect("StarterGui");
    let sg = doc.dom.insert(starter_gui, InstanceBuilder::new("ScreenGui").with_name("SliceGui"));
    let img = doc.dom.insert(sg, InstanceBuilder::new("ImageLabel").with_name("SliceImg"));
    doc.selection = vec![img];
    frames(&mut host, &mut doc, 2);
    let ns_btn = btn_of("rustudio_9SliceEditor");
    let ns_w = widget_of("9SliceEditor");
    host.trigger(super::Trigger::Fire(ns_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let preset16 = doc.find_named(ns_w, "Preset_16 px").expect("Preset_16 px");
    host.trigger(super::Trigger::Fire(preset16, "Activated"));
    frames(&mut host, &mut doc, 3);
    match doc.prop(img, "SliceCenter") {
        Some(Variant::Rect(rc)) => {
            assert!((rc.min.x - 16.0).abs() < 0.5 && (rc.min.y - 16.0).abs() < 0.5, "unexpected SliceCenter: {rc:?}");
        }
        other => panic!("unexpected SliceCenter after Preset_16 px: {other:?}"),
    }
    let revert_btn = doc.find_named(ns_w, "RevertButton").expect("RevertButton");
    host.trigger(super::Trigger::Fire(revert_btn, "Activated"));
    frames(&mut host, &mut doc, 3);
    host.trigger(super::Trigger::Fire(ns_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(ns_w).map(|i| i.children().len()), Some(0));

    // 12) PathEditor: open, click CreatePathBtn -> inserts starter Path2D with 3 control points, then apply S-Curve.
    doc.selection = vec![sg];
    frames(&mut host, &mut doc, 2);
    let pe_btn = btn_of("rustudio_PathEditor");
    let pe_w = widget_of("PathEditor");
    host.trigger(super::Trigger::Fire(pe_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let create_path = doc.find_named(pe_w, "CreatePathBtn").expect("CreatePathBtn");
    host.trigger(super::Trigger::Fire(create_path, "Activated"));
    frames(&mut host, &mut doc, 4);
    assert!(
        doc.dom.descendants_of(sg).any(|i| i.class == "Path2D"),
        "PathEditor should create a Path2D under ScreenGui"
    );
    let preset_s = doc.find_named(pe_w, "PresetSCurve").expect("PresetSCurve");
    host.trigger(super::Trigger::Fire(preset_s, "Activated"));
    frames(&mut host, &mut doc, 3);
    host.trigger(super::Trigger::Fire(pe_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(pe_w).map(|i| i.children().len()), Some(0));

    // 13) TextureViewer: add a Decal with a Texture URI, open, verify table lists it and unmounts cleanly.
    let _dec = doc.dom.insert(
        p1,
        InstanceBuilder::new("Decal")
            .with_name("TestDecal")
            .with_property("Texture", Variant::Content("rbxassetid://123456".into())),
    );
    frames(&mut host, &mut doc, 1);
    let tv_btn = btn_of("rustudio_TextureViewer");
    let tv_w = widget_of("TextureViewer");
    host.trigger(super::Trigger::Fire(tv_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    assert!(doc.find_named(tv_w, "TexRow_1").is_some(), "TextureViewer should find Decal.Texture");
    host.trigger(super::Trigger::Fire(tv_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(tv_w).map(|i| i.children().len()), Some(0));

    // 14) PlayerEmulator: open, toggle MainSwitchToggle, open Country dropdown & pick JP, unmount cleanly.
    let pem_btn = btn_of("rustudio_PlayerEmulator");
    let pem_w = widget_of("PlayerEmulator");
    host.trigger(super::Trigger::Fire(pem_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let main_sw = doc.find_named(pem_w, "MainSwitchToggle").expect("MainSwitchToggle");
    host.trigger(super::Trigger::Fire(main_sw, "Activated"));
    frames(&mut host, &mut doc, 2);
    let c_dd = doc.find_named(pem_w, "CountryDropdownBtn").expect("CountryDropdownBtn");
    host.trigger(super::Trigger::Fire(c_dd, "Activated"));
    frames(&mut host, &mut doc, 2);
    let jp_btn = doc.find_named(pem_w, "Country_JP").expect("Country_JP");
    host.trigger(super::Trigger::Fire(jp_btn, "Activated"));
    frames(&mut host, &mut doc, 3);
    host.trigger(super::Trigger::Fire(pem_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(pem_w).map(|i| i.children().len()), Some(0));

    // 15) EventEmulator: open, click SaveBtn & SendBtn -> adds RepopulatableHistory item, unmount cleanly.
    let ev_btn = btn_of("rustudio_EventEmulator");
    let ev_w = widget_of("EventEmulator");
    host.trigger(super::Trigger::Fire(ev_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let save_btn = doc.find_named(ev_w, "SaveBtn").expect("SaveBtn");
    host.trigger(super::Trigger::Fire(save_btn, "Activated"));
    frames(&mut host, &mut doc, 2);
    let send_btn = doc.find_named(ev_w, "SendBtn").expect("SendBtn");
    host.trigger(super::Trigger::Fire(send_btn, "Activated"));
    frames(&mut host, &mut doc, 2);
    assert!(doc.find_named(ev_w, "HistoryItem_2").is_some(), "EventEmulator SaveBtn should append to RepopulatableHistory");
    host.trigger(super::Trigger::Fire(ev_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert_eq!(doc.dom.get_by_ref(ev_w).map(|i| i.children().len()), Some(0));

    // 16) ForceVisualizationControl: CoreGui viewport HUD mounts, toggles DrawTotalNetForce, and unmounts cleanly.
    let fv_btn = btn_of("rustudio_ForceVisualizationControl");
    let cg = doc.find_child(doc.dom.root_ref(), "CoreGui").expect("CoreGui");
    host.trigger(super::Trigger::Fire(fv_btn, "Click"));
    frames(&mut host, &mut doc, 4);
    let fv_hud = doc.find_named(cg, "RustudioForceVisualization").expect("ForceVisualization CoreGui HUD");
    let net_btn = doc.find_named(fv_hud, "Toggle_DrawTotalNetForce").expect("Toggle_DrawTotalNetForce");
    host.trigger(super::Trigger::Fire(net_btn, "Activated"));
    frames(&mut host, &mut doc, 2);
    host.trigger(super::Trigger::Fire(fv_btn, "Click"));
    frames(&mut host, &mut doc, 2);
    assert!(doc.find_named(cg, "RustudioForceVisualization").is_none(), "ForceVisualization HUD should unmount cleanly");

    // Verify every bundled Vide plugin's placement matches STUDIO-PANELS.md.
    use crate::panels::{placement, Spot};
    for (plugin_name, want_spot) in [
        ("rustudio_AlignmentTool", Spot::Left),
        ("rustudio_FindInPlace", Spot::Left),
        ("rustudio_LocalizationTools", Spot::Left),
        ("rustudio_PlayerEmulator", Spot::Left),
        ("rustudio_TagEditor", Spot::Right),
        ("rustudio_CollisionGroups", Spot::Right),
        ("rustudio_StyleEditor", Spot::Right),
        ("rustudio_PathEditor", Spot::Right),
        ("rustudio_EventEmulator", Spot::Right),
        ("rustudio_MaterialManager", Spot::Bottom),
        ("rustudio_AudioDiscovery", Spot::Bottom),
        ("rustudio_TextureViewer", Spot::Bottom),
        ("rustudio_ObjectBrowser", Spot::Center),
    ] {
        let pk = super::widgets_ui::studio_plugin_placement_key(plugin_name)
            .unwrap_or_else(|| panic!("missing placement_key for {plugin_name}"));
        let p = placement(pk);
        assert_eq!(p.spot, want_spot, "{plugin_name} ({pk}) should dock at {want_spot:?}");
        assert!(!p.floats, "{plugin_name} ({pk}) should open docked, not floating");
    }
    // WindControl uses a CoreGui viewport HUD; PivotEditor, 9SliceEditor, and ForceVisualizationControl float.
    assert_eq!(super::widgets_ui::studio_plugin_placement_key("rustudio_WindControl"), None);
    assert_eq!(super::widgets_ui::studio_plugin_placement_key("rustudio_PivotEditor"), None);
    assert_eq!(super::widgets_ui::studio_plugin_placement_key("rustudio_9SliceEditor"), None);
    assert_eq!(super::widgets_ui::studio_plugin_placement_key("rustudio_ForceVisualizationControl"), None);
    let piv_state = ui_items
        .iter()
        .find_map(|u| match &u.kind {
            super::UiKind::DockWidget { id, info } if id == "PivotEditor" => Some(info.initial_dock_state.as_str()),
            _ => None,
        })
        .expect("missing DockInfo for PivotEditor");
    assert_eq!(piv_state, "Float", "PivotEditor should open floating");

    // Regression: opening a new place calls replace_builtins(choices) with
    // Roblox plugins_enabled=false; all bundled Vide suite plugins must reload
    // so Align / TagEditor / WindControl / etc. never turn greyed out!
    let mut doc2 = Document::new_place();
    host.replace_builtins(rustudio_core::rustudio_settings::BuiltinToolChoices {
        plugins_enabled: false,
        ..Default::default()
    });
    frames(&mut host, &mut doc2, 4);
    for name in [
        "rustudio_AlignmentTool",
        "rustudio_WindControl",
        "rustudio_TagEditor",
        "rustudio_CollisionGroups",
        "rustudio_MaterialManager",
        "rustudio_ObjectBrowser",
        "rustudio_LocalizationTools",
        "rustudio_FindInPlace",
        "rustudio_StyleEditor",
        "rustudio_AudioDiscovery",
        "rustudio_PivotEditor",
        "rustudio_9SliceEditor",
        "rustudio_PathEditor",
        "rustudio_TextureViewer",
        "rustudio_PlayerEmulator",
        "rustudio_EventEmulator",
        "rustudio_ForceVisualizationControl",
    ] {
        let info = host
            .loaded()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name} missing after replace_builtins on new place"));
        assert!(info.running, "{name} should be running after replace_builtins");
        assert!(info.errors.is_empty(), "{name} had errors after replace_builtins: {:?}", info.errors);
    }
}

#[test]
fn decal_content_alias_allows_local_plugin_toolbar_registration() {
    temp_data();
    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    let id = host
        .load(source(
            "DecalToolbarRegression",
            r#"
        local toolbar = plugin:CreateToolbar("Decal regression")
        local decal = Instance.new("Decal")
        local uri = "rbxassetid://123456789"
        decal.TextureContent = Content.fromUri(uri)
        assert(typeof(decal.ColorMapContent) == "Content")
        assert(decal.ColorMapContent.Uri == uri)
        decal.ColorMapContent = Content.fromUri("rbxassetid://987654321")
        assert(decal.TextureContent.Uri == "rbxassetid://987654321")
        decal.Texture = uri
        assert(decal.ColorMapContent.Uri == uri)
        decal:Destroy()
        for _, name in ipairs({"COPY", "SET", "SYNC"}) do
            local b = toolbar:CreateButton(name, "", "")
            b.Enabled = false
            b.ClickableWhenViewportHidden = false
        end
    "#,
        ))
        .unwrap();
    frames(&mut host, &mut doc, 2);
    let model = host.ui_model_for_edit(&doc);
    let group = model
        .groups
        .iter()
        .find(|g| g.plugin == id && g.name == "Decal regression")
        .expect("local toolbar must be registered");
    assert_eq!(group.buttons.len(), 3, "all buttons must reach the ribbon model");
    assert!(host.loaded().iter().find(|p| p.id == id).is_some_and(|p| p.errors.is_empty()));
}

#[test]
fn local_signed_rbxm_plugin_strips_hash_sign_and_loads_toolbar() {
    temp_data();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Script")
            .with_name("Main")
            .with_property(
                "Source",
                r#"plugin:CreateToolbar("SignedLocal"):CreateButton("OPEN", "", "")"#.to_string(),
            ),
    );
    let tops: Vec<Ref> = dom.root().children().to_vec();
    let mut bin = Vec::new();
    rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
    // Splice synthetic HASH and SIGN chunks before END\0.
    let end_pos = bin.len() - (16 + 9);
    let mut signed = Vec::with_capacity(bin.len() + 64);
    signed.extend_from_slice(&bin[..end_pos]);
    for (tag, payload) in [(b"HASH", b"fake-hash".as_slice()), (b"SIGN", b"fake-sig".as_slice())] {
        signed.extend_from_slice(tag);
        signed.extend_from_slice(&0u32.to_le_bytes());
        signed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        signed.extend_from_slice(&0u32.to_le_bytes());
        signed.extend_from_slice(payload);
    }
    signed.extend_from_slice(&bin[end_pos..]);

    let dir = std::env::temp_dir().join(format!("rustudio-signed-plugin-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("SignedPlugin.rbxm");
    std::fs::write(&path, &signed).unwrap();

    let mut doc = Document::new_place();
    let mut host = PluginHost::default();
    let id = host.load(PluginSource::File(path.clone())).unwrap();
    frames(&mut host, &mut doc, 2);

    let model = host.ui_model_for_edit(&doc);
    let group = model
        .groups
        .iter()
        .find(|g| g.plugin == id && g.name == "SignedLocal")
        .expect("signed local .rbxm plugin toolbar must appear");
    assert_eq!(group.buttons.len(), 1);
    assert_eq!(group.buttons[0].id, "OPEN");
    let _ = std::fs::remove_dir_all(&dir);
}
