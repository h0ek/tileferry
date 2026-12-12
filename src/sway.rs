use crate::compositor::{Session, Target, Workspace, physical_size, unique_window};
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, Read, Write};

const COMMAND: u32 = 0;
const WORKSPACES: u32 = 1;
const OUTPUTS: u32 = 3;
const TREE: u32 = 4;
const VERSION: u32 = 7;

#[derive(Debug, Deserialize)]
struct Output {
    name: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    transform: String,
    current_mode: Option<Mode>,
}

#[derive(Debug, Deserialize)]
struct Mode {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct SwayWorkspace {
    id: i64,
    name: String,
    output: String,
    focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Client {
    id: i64,
    pid: i64,
}

fn query(session: &Session, kind: u32, payload: &str) -> io::Result<Vec<u8>> {
    let mut stream = session.connect()?;
    let mut message = b"i3-ipc".to_vec();
    message.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(payload.as_bytes());
    stream.write_all(&message)?;

    let mut magic = [0; 6];
    let mut length = [0; 4];
    let mut reply_kind = [0; 4];
    stream.read_exact(&mut magic)?;
    stream.read_exact(&mut length)?;
    stream.read_exact(&mut reply_kind)?;
    let length = u32::from_ne_bytes(length);
    if &magic != b"i3-ipc" || u32::from_ne_bytes(reply_kind) != kind || length > 8 * 1024 * 1024 {
        return Err(io::Error::other("invalid Sway IPC response header"));
    }
    let mut data = vec![0; length as usize];
    stream.read_exact(&mut data)?;
    Ok(data)
}

pub(crate) fn outputs(session: &Session) -> io::Result<Vec<crate::compositor::OutputInfo>> {
    let outputs: Vec<Value> = serde_json::from_slice(&query(session, OUTPUTS, "")?)?;
    Ok(outputs
        .iter()
        .filter_map(|output| {
            if !output.get("active")?.as_bool()? {
                return None;
            }
            let name = output.get("name")?.as_str()?.to_owned();
            let mode = output.get("current_mode")?;
            let (mut width, mut height) = crate::compositor::output_dimensions(mode)?;
            if matches!(
                output.get("transform").and_then(Value::as_str),
                Some("90" | "270" | "flipped-90" | "flipped-270")
            ) {
                std::mem::swap(&mut width, &mut height);
            }
            Some(crate::compositor::OutputInfo {
                name,
                physical: (width, height),
                logical: output
                    .get("rect")
                    .and_then(crate::compositor::output_dimensions),
                scale: output
                    .get("scale")
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0),
                refresh: mode
                    .get("refresh")
                    .and_then(Value::as_f64)
                    .filter(|n| *n > 0.0)
                    .map(|n| n / 1000.0),
            })
        })
        .collect())
}

pub(crate) fn probe(session: &Session) -> io::Result<()> {
    let version: Value = serde_json::from_slice(&query(session, VERSION, "")?)?;
    if version.get("major").is_some_and(Value::is_u64) {
        Ok(())
    } else {
        Err(io::Error::other("invalid Sway IPC version"))
    }
}

fn parse_outputs(data: &[u8]) -> io::Result<Vec<Output>> {
    let mut outputs: Vec<Output> = serde_json::from_slice(data)?;
    outputs.retain(|output| output.active);
    Ok(outputs)
}

fn parse_workspaces(data: &[u8]) -> io::Result<Vec<SwayWorkspace>> {
    Ok(serde_json::from_slice(data)?)
}

pub(crate) fn focused_target(session: &Session) -> io::Result<Target> {
    let workspace = parse_workspaces(&query(session, WORKSPACES, "")?)?
        .into_iter()
        .find(|workspace| workspace.focused)
        .ok_or_else(|| io::Error::other("no focused Sway workspace"))?;
    let output = parse_outputs(&query(session, OUTPUTS, "")?)?
        .into_iter()
        .find(|output| output.name == workspace.output)
        .ok_or_else(|| io::Error::other("focused Sway output is no longer active"))?;
    Ok(Target {
        monitor: output.name,
        size: output.current_mode.and_then(|mode| {
            let rotated = matches!(
                output.transform.as_str(),
                "90" | "270" | "flipped-90" | "flipped-270"
            );
            physical_size(mode.width, mode.height, rotated)
        }),
        workspace: Some(Workspace {
            id: Some(workspace.id),
            address: None,
            name: workspace.name,
        }),
    })
}

fn collect_clients(node: &Value, clients: &mut Vec<Client>) {
    if let (Some(id), Some(pid)) = (
        node.get("id").and_then(Value::as_i64),
        node.get("pid").and_then(Value::as_i64),
    ) && id > 0
        && pid > 0
    {
        clients.push(Client { id, pid });
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                collect_clients(child, clients);
            }
        }
    }
}

pub(crate) fn window_for_pid(session: &Session, pid: i64) -> io::Result<Option<String>> {
    let tree: Value = serde_json::from_slice(&query(session, TREE, "")?)?;
    let mut clients = Vec::new();
    collect_clients(&tree, &mut clients);
    unique_window(
        clients
            .into_iter()
            .filter(|client| client.pid == pid)
            .map(|client| client.id.to_string()),
    )
}

pub(crate) fn fullscreen_window(session: &Session, window: &str, pid: i64) -> io::Result<()> {
    let id = window.parse::<u64>().map_err(io::Error::other)?;
    if id == 0 || window_for_pid(session, pid)?.as_deref() != Some(window) {
        return Err(io::Error::other(
            "Sway window no longer matches the wrapper PID",
        ));
    }
    let command = format!("[con_id={id}] fullscreen enable");
    let result: Value = serde_json::from_slice(&query(session, COMMAND, &command)?)?;
    if result.as_array().is_some_and(|replies| {
        replies.len() == 1 && replies[0].get("success") == Some(&Value::Bool(true))
    }) {
        Ok(())
    } else {
        Err(io::Error::other("Sway rejected compositor fullscreen"))
    }
}

pub(crate) fn move_window(
    session: &Session,
    window: &str,
    pid: i64,
    monitor: &str,
    workspace: &Workspace,
) -> io::Result<()> {
    let outputs = parse_outputs(&query(session, OUTPUTS, "")?)?;
    let workspaces = parse_workspaces(&query(session, WORKSPACES, "")?)?;
    if !outputs.iter().any(|item| item.name == monitor)
        || !workspaces.iter().any(|item| {
            Some(item.id) == workspace.id && item.name == workspace.name && item.output == monitor
        })
    {
        return Err(io::Error::other(
            "target Sway workspace or output is no longer available",
        ));
    }
    let id = window.parse::<u64>().map_err(io::Error::other)?;
    let name = &workspace.name;
    // Sway treats keywords, command separators and config-variable references specially.
    if name.is_empty()
        || name.trim() != name
        || name.eq_ignore_ascii_case("number")
        || name.contains(['"', '\'', '\\', '$', ';', ','])
        || name.chars().any(char::is_control)
        || [
            "next",
            "prev",
            "next_on_output",
            "prev_on_output",
            "current",
            "back_and_forth",
        ]
        .iter()
        .any(|keyword| name.eq_ignore_ascii_case(keyword))
    {
        return Err(io::Error::other(
            "Sway workspace name has no safe move selector",
        ));
    }
    if window_for_pid(session, pid)?.as_deref() != Some(window) {
        return Err(io::Error::other(
            "Sway window no longer matches the wrapper PID",
        ));
    }
    let command =
        format!(r#"[con_id={id}] move --no-auto-back-and-forth container to workspace "{name}""#);
    let result: Value = serde_json::from_slice(&query(session, COMMAND, &command)?)?;
    if result.as_array().is_some_and(|replies| {
        replies.len() == 1 && replies[0].get("success") == Some(&Value::Bool(true))
    }) {
        Ok(())
    } else {
        Err(io::Error::other("Sway rejected the window move"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_native_resolution_and_ignores_inactive_outputs() {
        let outputs = br#"[
            {"name":"eDP-1","active":true,"focused":false,"current_mode":{"width":2880,"height":1800},"rect":{"width":1728,"height":1080}},
            {"name":"DP-3","active":true,"focused":true,"current_mode":{"width":2560,"height":1440},"rect":{"width":2560,"height":1440}},
            {"name":"DP-4","active":false,"focused":false,"current_mode":{"width":1920,"height":1080}}
        ]"#;
        let result = parse_outputs(outputs).unwrap();
        assert_eq!(result.len(), 2);
        let native = result[0].current_mode.as_ref().unwrap();
        assert_eq!((native.width, native.height), (2880, 1800));
        assert_eq!(result[1].name, "DP-3");
    }

    #[test]
    fn finds_windows_inside_tiling_and_floating_trees() {
        let tree: Value = serde_json::from_str(
            r#"{
            "id":1,"nodes":[{"id":2,"nodes":[{"id":10,"pid":42}],
            "floating_nodes":[{"id":11,"pid":43}]}]
        }"#,
        )
        .unwrap();
        let mut clients = Vec::new();
        collect_clients(&tree, &mut clients);
        assert_eq!(
            clients,
            vec![Client { id: 10, pid: 42 }, Client { id: 11, pid: 43 }]
        );
    }

    #[test]
    fn parses_focused_workspace_and_output() {
        let workspaces = br#"[
            {"id":11,"num":1,"name":"1","output":"eDP-1","focused":false},
            {"id":14,"num":-1,"name":"Gaming desk","output":"DP-3","focused":true}
        ]"#;
        let result = parse_workspaces(workspaces).unwrap();
        let selected = result.iter().find(|item| item.focused).unwrap();
        assert_eq!(selected.name, "Gaming desk");
        assert_eq!(selected.output, "DP-3");
    }

    #[test]
    fn supports_outputs_with_missing_output_focus_flag() {
        let outputs = br#"[
            {"name":"eDP-1","active":true,"current_mode":{"width":2880,"height":1800}},
            {"name":"DP-3","active":true,"current_mode":{"width":2560,"height":1440}}
        ]"#;
        let result = parse_outputs(outputs).unwrap();
        assert_eq!(result[0].name, "eDP-1");
        assert_eq!(result[1].name, "DP-3");
    }
}
