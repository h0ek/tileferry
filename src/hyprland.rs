use crate::compositor::{Session, Target, Workspace, physical_size, unique_window};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{self, Read, Write};

#[derive(Deserialize)]
struct Monitor {
    name: String,
    width: u32,
    height: u32,
    #[serde(default)]
    transform: u32,
    focused: bool,
    #[serde(rename = "activeWorkspace")]
    workspace: Option<Workspace>,
}

#[derive(Deserialize)]
struct HyprWorkspace {
    #[serde(flatten)]
    workspace: Workspace,
    monitor: String,
}

#[derive(Deserialize)]
struct Client {
    address: String,
    pid: i64,
    mapped: bool,
}

fn request(session: &Session, command: &str) -> io::Result<Vec<u8>> {
    const MAX_REPLY: u64 = 8 * 1024 * 1024;
    let mut stream = session.connect()?;
    stream.write_all(command.as_bytes())?;
    let mut data = Vec::new();
    stream.take(MAX_REPLY + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_REPLY {
        return Err(io::Error::other("Hyprland IPC response is too large"));
    }
    Ok(data)
}

fn query<T: DeserializeOwned>(session: &Session, command: &str) -> io::Result<T> {
    Ok(serde_json::from_slice(&request(session, command)?)?)
}

pub(crate) fn outputs(session: &Session) -> io::Result<Vec<crate::compositor::OutputInfo>> {
    let monitors: Vec<Value> = query(session, "j/monitors")?;
    Ok(monitors
        .iter()
        .filter_map(|monitor| {
            if monitor.get("disabled").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let name = monitor.get("name")?.as_str()?.to_owned();
            let (mut width, mut height) = crate::compositor::output_dimensions(monitor)?;
            if matches!(
                monitor.get("transform").and_then(Value::as_u64),
                Some(1 | 3 | 5 | 7)
            ) {
                std::mem::swap(&mut width, &mut height);
            }
            let scale = monitor
                .get("scale")
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0);
            Some(crate::compositor::OutputInfo {
                name,
                physical: (width, height),
                logical: None,
                scale,
                refresh: monitor
                    .get("refreshRate")
                    .and_then(Value::as_f64)
                    .filter(|n| *n > 0.0),
            })
        })
        .collect())
}

pub(crate) fn probe(session: &Session) -> io::Result<()> {
    let version: Value = query(session, "j/version")?;
    if version.is_object() {
        Ok(())
    } else {
        Err(io::Error::other("invalid Hyprland IPC version"))
    }
}

pub(crate) fn focused_target(session: &Session) -> io::Result<Target> {
    let monitors: Vec<Monitor> = query(session, "j/monitors")?;
    let monitor = monitors
        .into_iter()
        .find(|monitor| monitor.focused)
        .ok_or_else(|| io::Error::other("no focused Hyprland monitor"))?;
    Ok(Target {
        monitor: monitor.name,
        size: physical_size(monitor.width, monitor.height, monitor.transform % 2 == 1),
        workspace: monitor
            .workspace
            .filter(|workspace| !workspace.name.is_empty()),
    })
}

pub(crate) fn window_for_pid(session: &Session, pid: i64) -> io::Result<Option<String>> {
    let clients: Vec<Client> = query(session, "j/clients")?;
    unique_window(
        clients
            .into_iter()
            .filter(|client| client.mapped && client.pid == pid)
            .map(|client| client.address),
    )
}

pub(crate) fn fullscreen_window(session: &Session, address: &str, pid: i64) -> io::Result<()> {
    if !address
        .strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        || window_for_pid(session, pid)?.as_deref() != Some(address)
    {
        return Err(io::Error::other(
            "Hyprland window no longer matches the wrapper PID",
        ));
    }
    let command = format!(
        r#"/eval local window = hl.get_window("address:{address}"); assert(window and window.mapped and window.pid == {pid}, "window no longer matches the wrapper PID"); hl.dispatch(hl.dsp.window.fullscreen({{ mode = "fullscreen", action = "set", window = window }}))"#
    );
    let reply = request(session, &command)?;
    if reply.trim_ascii() == b"ok" {
        Ok(())
    } else {
        Err(io::Error::other(
            "Hyprland rejected compositor fullscreen; use the manual fullscreen binding if Lua IPC is unavailable",
        ))
    }
}

pub(crate) fn move_window(
    session: &Session,
    address: &str,
    pid: i64,
    monitor: &str,
    workspace: &Workspace,
) -> io::Result<()> {
    if !address
        .strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(io::Error::other("invalid Hyprland window address"));
    }

    let selector = if let Some(address) = &workspace.address {
        address.clone()
    } else if let Some(id) = workspace.id.filter(|id| *id > 0) {
        id.to_string()
    } else {
        format!("name:{}", workspace.name)
    };
    let lua_selector = lua_string(&selector);
    let name = lua_string(&workspace.name);
    let output = lua_string(monitor);
    let identity = workspace
        .id
        .map(|id| format!(" and workspace.id == {id}"))
        .unwrap_or_default();
    let command = format!(
        r#"/eval
local window = hl.get_window("address:{address}")
assert(window and window.mapped and window.pid == {pid}, "window no longer matches the wrapper PID")
local workspace = hl.get_workspace({lua_selector})
assert(workspace and workspace.name == {name}{identity} and workspace.monitor and workspace.monitor.name == {output}, "target workspace or monitor is no longer available")
if not window.workspace or window.workspace.id ~= workspace.id then
    hl.dispatch(hl.dsp.window.move({{ workspace = workspace, window = window, follow = false }}))
    assert(window.workspace and window.workspace.id == workspace.id, "window did not move to the target workspace")
end"#
    );
    // Hyprland separates the IPC verb from its arguments with a space.
    let command = command.replace('\n', " ");
    let reply = request(session, &command)?;

    let reply = match reply.trim_ascii() {
        b"unknown request" | b"eval is only supported with the lua config manager" => {
            if selector.contains(',') || selector.chars().any(char::is_control) {
                return Err(io::Error::other(
                    "Hyprland workspace has no safe legacy move selector",
                ));
            }
            if window_for_pid(session, pid)?.as_deref() != Some(address) {
                return Err(io::Error::other(
                    "Hyprland window no longer matches the wrapper PID",
                ));
            }
            let workspaces: Vec<HyprWorkspace> = query(session, "j/workspaces")?;
            if !workspaces.iter().any(|item| {
                item.workspace.id == workspace.id
                    && item.workspace.name == workspace.name
                    && item.monitor == monitor
                    && workspace
                        .address
                        .as_ref()
                        .is_none_or(|address| item.workspace.address.as_ref() == Some(address))
            }) {
                return Err(io::Error::other(
                    "target Hyprland workspace or monitor is no longer available",
                ));
            }
            request(
                session,
                &format!("/dispatch movetoworkspacesilent {selector},address:{address}"),
            )?
        }
        _ => reply,
    };
    if reply.trim_ascii() == b"ok" {
        Ok(())
    } else {
        let reply = String::from_utf8_lossy(&reply);
        let reason: String = reply
            .trim()
            .lines()
            .next()
            .unwrap_or("empty reply")
            .chars()
            .take(240)
            .collect();
        Err(io::Error::other(format!(
            "Hyprland rejected the window move ({reason})"
        )))
    }
}

fn lua_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            ch if ch.is_ascii_control() => quoted.push_str(&format!("\\{:03}", u32::from(ch))),
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}
