//! Minimal client for Hyprland's IPC: queries and dispatchers on the request socket,
//! window events on the event socket.
//!
//! Both sockets speak plain text, so the three operations the router needs take less
//! code than a binding crate would pull in.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    env, fmt,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

/// Hyprland's handle for a window: `0x` followed by hex digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WindowAddress(String);

impl fmt::Display for WindowAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One running Hyprland instance, reached through its runtime directory.
pub(super) struct Hyprland {
    dir: PathBuf,
}

impl Hyprland {
    /// The instance of the current session, from the variables Hyprland exports to
    /// the programs it starts.
    pub(super) fn from_env() -> Result<Self> {
        let signature = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")
            .context("HYPRLAND_INSTANCE_SIGNATURE is not set: run this from a Hyprland session")?;
        let runtime = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        Ok(Self::at(Path::new(&runtime).join("hypr").join(signature)))
    }

    fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Windows as Hyprland opens them, until it closes the event socket.
    pub(super) fn opened_windows(&self) -> Result<impl Iterator<Item = Result<WindowAddress>>> {
        let events = self.connect(".socket2.sock")?;
        Ok(BufReader::new(events)
            .lines()
            .filter_map(|line| match line {
                Ok(event) => opened_window(&event).map(Ok),
                Err(error) => Some(Err(error).context("reading Hyprland events")),
            }))
    }

    /// PID of the client that owns a window, or `None` if the window is already gone
    /// or Hyprland does not know the PID.
    pub(super) fn window_pid(&self, window: &WindowAddress) -> Result<Option<u32>> {
        client_pid(&self.request("j/clients")?, window)
    }

    /// Move a window to a named workspace without following it. Hyprland creates the
    /// workspace on demand and removes it once its last window closes.
    pub(super) fn move_window_silently(
        &self,
        window: &WindowAddress,
        workspace: &str,
    ) -> Result<()> {
        // Hyprland evaluates the dispatcher as Lua. Only interpolate literal-safe
        // names, even if an unrelated cgroup happens to look like a sandbox unit.
        ensure!(
            workspace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid sandbox workspace {workspace:?}"
        );
        let reply = self.request(&format!(
            "dispatch hl.dsp.window.move({{ window = 'address:{window}', workspace = 'name:{workspace}', follow = false }})"
        ))?;
        ensure!(
            reply == "ok",
            "moving window {window} to workspace {workspace}: {reply}"
        );
        Ok(())
    }

    /// Hyprland answers one command per connection, then closes it.
    fn request(&self, command: &str) -> Result<String> {
        let mut socket = self.connect(".socket.sock")?;
        socket
            .write_all(command.as_bytes())
            .with_context(|| format!("sending '{command}' to Hyprland"))?;
        let mut reply = String::new();
        socket
            .read_to_string(&mut reply)
            .with_context(|| format!("reading Hyprland's reply to '{command}'"))?;
        Ok(reply)
    }

    fn connect(&self, socket: &str) -> Result<UnixStream> {
        let path = self.dir.join(socket);
        UnixStream::connect(&path).with_context(|| format!("connecting to {}", path.display()))
    }
}

/// The window named by an `openwindow>>ADDRESS,WORKSPACE,CLASS,TITLE` event. Events
/// drop the `0x` that dispatchers and client lists use.
fn opened_window(event: &str) -> Option<WindowAddress> {
    let (address, _) = event.strip_prefix("openwindow>>")?.split_once(',')?;
    if address.is_empty() || !address.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(WindowAddress(format!("0x{address}")))
}

/// The fields the router reads from each entry of `j/clients`.
#[derive(Deserialize)]
struct Client {
    address: String,
    pid: i32,
}

/// Hyprland reports `-1` for a client whose PID it could not read.
fn client_pid(clients: &str, window: &WindowAddress) -> Result<Option<u32>> {
    let clients: Vec<Client> =
        serde_json::from_str(clients).context("parsing Hyprland's client list")?;
    Ok(clients
        .into_iter()
        .find(|client| client.address == window.0)
        .and_then(|client| u32::try_from(client.pid).ok())
        .filter(|&pid| pid > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixListener, thread};

    fn window(address: &str) -> WindowAddress {
        WindowAddress(address.into())
    }

    /// Serve one connection on the request socket in `dir`: return what the client
    /// sent and answer with `reply`.
    fn serve_request(dir: &Path, reply: &'static str) -> thread::JoinHandle<String> {
        let listener =
            UnixListener::bind(dir.join(".socket.sock")).expect("binding the request socket");
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accepting the client");
            let mut request = [0; 256];
            let read = stream.read(&mut request).expect("reading the request");
            stream
                .write_all(reply.as_bytes())
                .expect("writing the reply");
            String::from_utf8_lossy(&request[..read]).into_owned()
        })
    }

    /// Write `events` to the first client of the event socket in `dir`, then hang up.
    fn serve_events(dir: &Path, events: &'static str) -> thread::JoinHandle<()> {
        let listener =
            UnixListener::bind(dir.join(".socket2.sock")).expect("binding the event socket");
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accepting the client");
            stream
                .write_all(events.as_bytes())
                .expect("writing the events");
        })
    }

    #[test]
    fn only_openwindow_events_name_a_window() {
        assert_eq!(
            opened_window("openwindow>>55a1b2c3,name:sbx-demo,firefox,Mozilla Firefox"),
            Some(window("0x55a1b2c3"))
        );
        assert_eq!(opened_window("openwindow>>,2,foot,foot"), None);
        assert_eq!(opened_window("openwindow>>a1',2,foot,foot"), None);
        assert_eq!(opened_window("closewindow>>55a1b2c3"), None);
        assert_eq!(opened_window("workspace>>2"), None);
    }

    #[test]
    fn the_pid_comes_from_the_matching_client() -> Result<()> {
        let clients = r#"[
            {"address": "0x1", "pid": 42, "class": "firefox"},
            {"address": "0x2", "pid": -1, "class": "unknown"}
        ]"#;
        assert_eq!(client_pid(clients, &window("0x1"))?, Some(42));
        assert_eq!(client_pid(clients, &window("0x2"))?, None);
        assert_eq!(client_pid(clients, &window("0x3"))?, None);
        Ok(())
    }

    #[test]
    fn moving_a_window_sends_a_silent_dispatch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = serve_request(dir.path(), "ok");
        Hyprland::at(dir.path().into()).move_window_silently(&window("0x1"), "sbx-demo")?;
        assert_eq!(
            server.join().expect("fake Hyprland"),
            "dispatch hl.dsp.window.move({ window = 'address:0x1', workspace = 'name:sbx-demo', follow = false })"
        );
        Ok(())
    }

    #[test]
    fn workspace_names_cannot_break_out_of_the_lua_literal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let error = Hyprland::at(dir.path().into())
            .move_window_silently(&window("0x1"), "sbx-demo'")
            .unwrap_err();
        assert!(error.to_string().contains("invalid sandbox workspace"));
        Ok(())
    }

    #[test]
    fn a_refused_dispatch_is_an_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = serve_request(dir.path(), "No such window found");
        let result =
            Hyprland::at(dir.path().into()).move_window_silently(&window("0x1"), "sbx-demo");
        server.join().expect("fake Hyprland");
        assert!(result.is_err_and(|error| error.to_string().contains("No such window")));
        Ok(())
    }

    #[test]
    fn opened_windows_are_read_from_the_event_socket() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = serve_events(
            dir.path(),
            "workspace>>2\nopenwindow>>a1,2,foot,foot\nopenwindow>>b2,2,firefox,Firefox\n",
        );
        let windows: Vec<_> = Hyprland::at(dir.path().into())
            .opened_windows()?
            .collect::<Result<_>>()?;
        server.join().expect("fake Hyprland");
        assert_eq!(windows, [window("0xa1"), window("0xb2")]);
        Ok(())
    }
}
