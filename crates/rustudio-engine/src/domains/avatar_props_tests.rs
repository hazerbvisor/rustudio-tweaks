use rustudio_core::doc::Document;

use crate::runtime::{RunMode, Runtime, World};

fn check_fitting_map(key: &str) -> mlua::Result<()> {
    let rt = Runtime::new().map_err(mlua::Error::RuntimeError)?;
    rt.enter(World::new(Document::new_place(), RunMode::Run));
    rt.bind_globals()?;
    rt.lua
        .load(
            r#"
return function(key)
    local wrap = Instance.new("WrapLayer")
    assert(wrap[key] == Content.none, key .. " did not default to Content.none")

    local uri = "rbxassetid://123"
    wrap[key] = Content.fromUri(uri)
    assert(wrap[key].Uri == uri, key .. " did not retain its Content URI")

    local ok, err = pcall(function() wrap[key] = "rbxassetid://456" end)
    assert(not ok and err == "Unable to assign property " .. key .. ". Content expected, got string", tostring(err))
    assert(wrap[key].Uri == uri, key .. " changed after a rejected write")

    wrap[key] = Content.none
    assert(wrap[key] == Content.none, key .. " did not clear to Content.none")
end
"#,
        )
        .eval::<mlua::Function>()?
        .call(key)
}

#[test]
fn wrap_layer_uniform_scale_content_contract() -> mlua::Result<()> {
    check_fitting_map("UniformScaleContent")
}

#[test]
fn wrap_layer_non_uniform_scale_content_contract() -> mlua::Result<()> {
    check_fitting_map("NonUniformScaleContent")
}

#[test]
fn wrap_layer_rotate_uniform_scale_content_contract() -> mlua::Result<()> {
    check_fitting_map("RotateUniformScaleContent")
}
