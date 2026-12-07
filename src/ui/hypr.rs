use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Hyprland ignores a floating window resizing itself, so ask it over IPC; false off Hyprland.
pub fn resize(width: f32, height: f32) -> bool {
    let (Some(dir), Some(sig)) = (
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
    ) else {
        return false;
    };
    let socket = PathBuf::from(dir)
        .join("hypr")
        .join(sig)
        .join(".socket.sock");
    let (w, h, pid) = (
        width.round() as i32,
        height.round() as i32,
        std::process::id(),
    );
    // Lua configs only take hl.dsp calls; hyprlang configs only take the old dispatcher.
    let lua = format!(
        "eval for _, win in ipairs(hl.get_windows()) do if win.pid == {pid} then \
         hl.dispatch(hl.dsp.window.resize({{ x = {w}, y = {h}, relative = false, window = win }})) end end"
    );
    let legacy = format!("dispatch resizewindowpixel exact {w} {h},pid:{pid}");
    [lua, legacy]
        .iter()
        .any(|cmd| request(&socket, cmd).is_some_and(|reply| reply.trim() == "ok"))
}

fn request(socket: &PathBuf, cmd: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(300)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_millis(300)))
        .ok()?;
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    Some(reply)
}
