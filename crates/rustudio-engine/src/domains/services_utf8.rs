//! `utf8.nfcnormalize` and `utf8.nfdnormalize` matching Roblox's behavior.
//!
//! Adapted from `roblox-engine-emulator` (`src/lua/normalize.rs` and
//! `data/unicode-normalization.rs`).

use mlua::{Lua, MultiValue, Table, Value};

mod table {
    include!("unicode_norm_data.rs");
}

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

const FIELD: u64 = (1 << 21) - 1;
const PAIR: u64 = (1 << 42) - 1;

fn decomposition(code: u32) -> Option<(u32, u32)> {
    let (first, last) = table::DECOMPOSABLE;
    if code < first || code > last {
        return None;
    }
    let idx = table::DECOMPOSITIONS
        .binary_search_by_key(&code, |entry| (entry >> 42) as u32)
        .ok()?;
    let entry = table::DECOMPOSITIONS[idx];
    Some((((entry >> 21) & FIELD) as u32, (entry & FIELD) as u32))
}

fn composite(previous: u32, code: u32) -> Option<u32> {
    if code < table::COMPOSING_MIN {
        return None;
    }
    if (L_BASE..L_BASE + L_COUNT).contains(&previous) && (V_BASE..V_BASE + V_COUNT).contains(&code) {
        return Some(S_BASE + ((previous - L_BASE) * V_COUNT + (code - V_BASE)) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&previous) && (T_BASE..T_BASE + T_COUNT).contains(&code) {
        return Some(previous + (code - T_BASE));
    }
    let pair = (u64::from(previous) << 21) | u64::from(code);
    let idx = table::COMPOSITIONS
        .binary_search_by_key(&pair, |&entry| table::DECOMPOSITIONS[usize::from(entry)] & PAIR)
        .ok()?;
    Some((table::DECOMPOSITIONS[usize::from(table::COMPOSITIONS[idx])] >> 42) as u32)
}

fn push(out: &mut String, code: u32) {
    out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
}

fn decompose(code: u32, out: &mut String) {
    if (S_BASE..S_BASE + S_COUNT).contains(&code) {
        let index = code - S_BASE;
        push(out, L_BASE + index / N_COUNT);
        push(out, V_BASE + index % N_COUNT / T_COUNT);
        if index % T_COUNT != 0 {
            push(out, T_BASE + index % T_COUNT);
        }
    } else if let Some((first, second)) = decomposition(code) {
        decompose(first, out);
        decompose(second, out);
    } else {
        push(out, code);
    }
}

pub fn nfd(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for ch in text.chars() {
        decompose(u32::from(ch), &mut out);
    }
    out
}

pub fn nfc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    for ch in text.chars() {
        let code = u32::from(ch);
        if let Some(prev) = last {
            if let Some(comp) = composite(prev, code) {
                last = Some(comp);
                continue;
            }
            push(&mut out, prev);
        }
        last = Some(code);
    }
    if let Some(prev) = last {
        push(&mut out, prev);
    }
    out
}

fn normalize_call(lua: &Lua, args: MultiValue, compose: bool) -> mlua::Result<Value> {
    let name = if compose { "nfcnormalize" } else { "nfdnormalize" };
    let Some(value) = args.front() else {
        return Err(mlua::Error::RuntimeError(format!(
            "missing argument #1 to '{name}' (string expected)"
        )));
    };
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Integer(_) | Value::Number(_) => match lua.coerce_string(value.clone())? {
            Some(s) => s,
            None => {
                return Err(mlua::Error::RuntimeError(format!(
                    "invalid argument #1 to '{name}' (string expected, got number)"
                )));
            }
        },
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "invalid argument #1 to '{name}' (string expected, got {})",
                crate::cmeta::type_name(other)
            )));
        }
    };
    let bytes = text.as_bytes();
    if bytes.is_ascii() {
        return Ok(Value::String(text));
    }
    let valid = match std::str::from_utf8(&bytes) {
        Ok(valid) => valid,
        Err(err) if err.error_len().is_none() => {
            return Err(mlua::Error::RuntimeError("End of string is invalid UTF-8".into()));
        }
        Err(_) => {
            return Err(mlua::Error::RuntimeError("String contains invalid UTF-8".into()));
        }
    };
    let out = if compose { nfc(valid) } else { nfd(valid) };
    Ok(Value::String(lua.create_string(out)?))
}

/// Installs Roblox-matching `utf8.nfcnormalize` and `utf8.nfdnormalize` on the
/// VM's `utf8` library table (once per VM).
pub fn ensure_installed(lua: &Lua) {
    if lua.named_registry_value::<bool>("rs_utf8_norm_installed").unwrap_or(false) {
        return;
    }
    let _ = lua.set_named_registry_value("rs_utf8_norm_installed", true);
    let Ok(nfc_fn) = lua.create_function(|lua, args: MultiValue| normalize_call(lua, args, true)) else {
        return;
    };
    let Ok(nfd_fn) = lua.create_function(|lua, args: MultiValue| normalize_call(lua, args, false)) else {
        return;
    };
    let Ok(nfc_w) = crate::cmeta::wrap_named(lua, "nfcnormalize", nfc_fn) else { return };
    let Ok(nfd_w) = crate::cmeta::wrap_named(lua, "nfdnormalize", nfd_fn) else { return };

    let patch = |tbl: &Table| {
        if let Ok(utf8) = tbl.raw_get::<Table>("utf8") {
            let was_ro = utf8.is_readonly();
            if was_ro {
                utf8.set_readonly(false);
            }
            let _ = utf8.raw_set("nfcnormalize", nfc_w.clone());
            let _ = utf8.raw_set("nfdnormalize", nfd_w.clone());
            if was_ro {
                utf8.set_readonly(true);
            }
        }
    };
    patch(&lua.globals());
    if let Ok(shared) = lua.named_registry_value::<Table>("rustudio_shared") {
        patch(&shared);
    }
}
