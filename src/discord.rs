//! Discord desktop RPC: https://docs.discord.com/developers/topics/rpc

use crate::{
    catalog::{Track, larger_cover},
    os::{AsWaitable, IpcStream, Waker, wait_readable},
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    io::{self, Read, Write},
    num::NonZeroU64,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RETRY: Duration = Duration::from_secs(5);
const APPLICATION_ID: &str = "1582483954437586968";
/// The longest title or artist Discord accepts, counted in UTF-16 units.
const MAX_LENGTH: usize = 128;
const MAX_COVER_LENGTH: usize = 256;

pub struct Presence(Arc<Worker>);

struct Worker {
    application_id: Option<NonZeroU64>,
    wake: Waker,
    state: Mutex<Desired>,
}

enum Desired {
    Active(Activity),
    Clear,
    Shutdown,
}

struct Activity {
    title: String,
    artist: String,
    cover: Option<String>,
    start: i64,
    length: i64,
}

impl Activity {
    fn payload(&self, with_cover: bool) -> Value {
        let mut activity = json!({
            "type": 2,
            "timestamps": {"start": self.start},
        });
        if !self.title.is_empty() {
            activity["details"] = json!(self.title);
        }
        if !self.artist.is_empty() {
            activity["state"] = json!(self.artist);
        }
        if let Some(cover) = self.cover.as_ref().filter(|_| with_cover) {
            activity["assets"] = json!({"large_image": cover});
        }
        if self.length > 0 {
            activity["timestamps"]["end"] = json!(self.start.saturating_add(self.length));
        }
        activity
    }
}

fn field(text: &str) -> Cow<'_, str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    let mut length = 0;
    let (capped, _) = trimmed
        .char_indices()
        .find(|(_, character)| {
            length += character.len_utf16();
            length > MAX_LENGTH
        })
        .map_or((trimmed, ""), |(end, _)| trimmed.split_at(end));
    if capped.chars().count() < 2 {
        Cow::Owned(format!("{capped}\u{200b}"))
    } else {
        Cow::Borrowed(capped)
    }
}

impl Presence {
    pub fn publish(
        presence: &mut Option<Self>,
        application_id: Option<NonZeroU64>,
        track: &Track,
        position: f64,
        duration: f64,
        speed: f64,
    ) {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let start = (now.as_secs_f64() - position / speed).round() as i64;
        let length = (duration / speed).round() as i64;
        let title = field(&track.title);
        let artist = field(&track.artist);
        let cover = track
            .thumbnail
            .as_deref()
            .map(|url| larger_cover(url).0)
            .filter(|url| url.starts_with("https://") && url.len() <= MAX_COVER_LENGTH);
        let next = || Activity {
            title: title.as_ref().to_owned(),
            artist: artist.as_ref().to_owned(),
            cover: cover.map(str::to_owned),
            start,
            length,
        };
        if let Some(worker) = presence {
            let mut state = worker.0.state();
            if matches!(
                &*state,
                Desired::Active(a)
                    if a.title == *title
                        && a.artist == *artist
                        && a.cover.as_deref() == cover
                        && (a.length > 0) == (length > 0)
                        && a.length.abs_diff(length) <= 1
                        && a.start.abs_diff(start) <= 1
            ) {
                return;
            }
            *state = Desired::Active(next());
            worker.0.wake.wake();
            return;
        }
        let Ok(wake) = Waker::new() else { return };
        let worker = Arc::new(Worker {
            application_id,
            wake,
            state: Mutex::new(Desired::Active(next())),
        });
        let background = worker.clone();
        if std::thread::Builder::new()
            .name("Discord".into())
            .spawn(move || background.run())
            .is_ok()
        {
            *presence = Some(Self(worker));
        }
    }

    /// Clear the current activity while keeping the worker and IPC socket alive across
    /// pauses, buffering and track changes.
    pub fn clear(presence: &mut Option<Self>) {
        let Some(worker) = presence else {
            return;
        };
        let mut state = worker.0.state();
        if matches!(*state, Desired::Active(_)) {
            *state = Desired::Clear;
            worker.0.wake.wake();
        }
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        *self.0.state() = Desired::Shutdown;
        self.0.wake.wake();
    }
}

impl Worker {
    fn state(&self) -> MutexGuard<'_, Desired> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_timeout(&self) -> Option<Option<Instant>> {
        match &*self.state() {
            Desired::Shutdown => None,
            Desired::Clear => Some(None),
            Desired::Active(_) => Some(Some(Instant::now() + RETRY)),
        }
    }

    fn run(&self) {
        loop {
            match self.wait_timeout() {
                None => return,
                Some(None) => {
                    if wait_readable([Some(self.wake.as_waitable())], None).is_err()
                        || self.wake.drain().is_err()
                    {
                        return;
                    }
                    continue;
                }
                Some(Some(_)) => {}
            }
            if let Ok(mut socket) = connect()
                && self.session(&mut socket).is_ok()
            {
                return;
            }
            let Some(timeout) = self.wait_timeout() else {
                return;
            };
            if wait_readable([Some(self.wake.as_waitable())], timeout).is_err()
                || self.wake.drain().is_err()
            {
                return;
            }
        }
    }

    fn session(&self, socket: &mut IpcStream) -> io::Result<()> {
        let timeout = Some(Duration::from_secs(2));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        let id = self
            .application_id
            .map_or_else(|| APPLICATION_ID.to_owned(), |id| id.to_string());
        send(socket, 0, &json!({"v": 1, "client_id": id}))?;
        if receive(socket)?["evt"] != "READY" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut nonce = 0_u64;
        let mut sent_clear = false;
        let mut with_cover = true;
        loop {
            self.wake.drain()?;
            let (activity, shutdown) = match &*self.state() {
                Desired::Active(activity) => (Some(activity.payload(with_cover)), false),
                Desired::Clear => (None, false),
                Desired::Shutdown => (None, true),
            };
            if activity.is_some() || !sent_clear {
                nonce += 1;
                send(
                    socket,
                    1,
                    &json!({
                        "cmd": "SET_ACTIVITY",
                        "args": {"pid": std::process::id(), "activity": activity},
                        "nonce": nonce.to_string(),
                    }),
                )?;
                sent_clear = activity.is_none();
            }
            if shutdown {
                return Ok(());
            }
            loop {
                let [changed, readable] = wait_readable(
                    [Some(self.wake.as_waitable()), Some(socket.as_waitable())],
                    None,
                )?;
                if changed {
                    with_cover = true;
                    break;
                }
                if readable && receive(socket)?["evt"] == "ERROR" {
                    // One refused field refuses the whole status, so try again without the cover.
                    if std::mem::take(&mut with_cover) {
                        break;
                    }
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
    }
}

#[cfg(unix)]
fn ipc_directories(base: PathBuf) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        vec![
            base.clone(),
            base.join("app/com.discordapp.Discord"),
            base.join("snap.discord"),
        ]
    }
    #[cfg(not(target_os = "linux"))]
    {
        vec![base]
    }
}

fn connect_in(directories: &[PathBuf]) -> io::Result<IpcStream> {
    directories
        .iter()
        .find_map(|directory| {
            (0..10)
                .find_map(|n| IpcStream::connect(directory.join(format!("discord-ipc-{n}"))).ok())
        })
        .ok_or(io::ErrorKind::NotFound.into())
}

fn connect() -> io::Result<IpcStream> {
    #[cfg(unix)]
    let directories = {
        let base = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|path| !path.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        ipc_directories(base)
    };
    #[cfg(windows)]
    let directories = [PathBuf::from(r"\\?\pipe")];
    connect_in(&directories)
}

fn send(socket: &mut IpcStream, opcode: u32, body: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(body)?;
    socket.write_all(&opcode.to_le_bytes())?;
    socket.write_all(&(body.len() as u32).to_le_bytes())?;
    socket.write_all(&body)
}

fn receive(socket: &mut IpcStream) -> io::Result<Value> {
    let mut word = [0; 4];
    socket.read_exact(&mut word)?;
    let opcode = u32::from_le_bytes(word);
    socket.read_exact(&mut word)?;
    let length = u32::from_le_bytes(word);
    if length > 64 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length as usize];
    socket.read_exact(&mut bytes)?;
    let body = serde_json::from_slice(&bytes)?;
    match opcode {
        1 => Ok(body),
        3 => {
            send(socket, 4, &body)?;
            Ok(Value::Null)
        }
        _ => Err(io::ErrorKind::ConnectionAborted.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_tracks_seeks_and_clears_on_disconnect() -> io::Result<()> {
        check_session(NonZeroU64::new(219), "219")
    }

    #[test]
    fn sharing_without_a_saved_id_uses_the_project_application() -> io::Result<()> {
        check_session(None, "1582483954437586968")
    }

    fn check_session(id: Option<NonZeroU64>, expected_id: &str) -> io::Result<()> {
        let track = serde_json::from_value(json!({
            "id": "test", "title": "Night Drive", "artist": "Test Artist"
        }))?;
        let worker = Arc::new(Worker {
            application_id: id,
            wake: Waker::new()?,
            state: Mutex::new(Desired::Clear),
        });
        let mut presence = Some(Presence(worker.clone()));
        Presence::publish(&mut presence, id, &track, 30., 180., 1.5);
        let (mut client, mut server) = IpcStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        let task = std::thread::spawn(move || worker.session(&mut client));
        let mut header = [0; 8];
        server.read_exact(&mut header)?;
        assert_eq!(&header[..4], &[0; 4]);
        let mut body = vec![0; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
        server.read_exact(&mut body)?;
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?,
            json!({"v":1,"client_id":expected_id})
        );
        send(&mut server, 1, &json!({"evt":"READY"}))?;
        let first = receive(&mut server)?;
        assert_eq!(first["cmd"], "SET_ACTIVITY");
        let song = &first["args"]["activity"];
        assert_eq!(song["type"], 2);
        assert_eq!(song["details"], "Night Drive");
        assert_eq!(song["state"], "Test Artist");
        let start = song["timestamps"]["start"].as_i64().unwrap();
        assert_eq!(song["timestamps"]["end"], start + 120);
        Presence::publish(&mut presence, id, &track, 30., 180., 1.5);
        Presence::publish(&mut presence, id, &track, 90., 180., 1.5);
        let seek = receive(&mut server)?;
        let new_start = seek["args"]["activity"]["timestamps"]["start"]
            .as_i64()
            .unwrap();
        assert!((start - new_start).abs_diff(40) <= 1);
        drop(presence);
        let clear = receive(&mut server)?;
        assert_eq!(clear["args"].get("activity"), Some(&Value::Null));
        task.join().unwrap()
    }

    fn accept(server: &mut IpcStream) -> io::Result<()> {
        let mut header = [0; 8];
        server.read_exact(&mut header)?;
        let mut body = vec![0; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
        server.read_exact(&mut body)?;
        send(server, 1, &json!({"evt": "READY"}))
    }

    #[test]
    fn a_refused_cover_leaves_the_song_without_it() -> io::Result<()> {
        let song = |title: &str, cover: &str| -> Track {
            serde_json::from_value(json!({
                "id": title, "title": title, "artist": "Artist", "thumbnail": cover
            }))
            .unwrap()
        };
        let worker = Arc::new(Worker {
            application_id: None,
            wake: Waker::new()?,
            state: Mutex::new(Desired::Clear),
        });
        let mut presence = Some(Presence(worker.clone()));
        let first = song(
            "First",
            "https://example.com/1.jpg#https://example.com/big.jpg",
        );
        Presence::publish(&mut presence, None, &first, 0., 120., 1.);
        let (mut client, mut server) = IpcStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        let task = std::thread::spawn(move || worker.session(&mut client));
        accept(&mut server)?;
        let shown = |message: Value| {
            let activity = &message["args"]["activity"];
            (
                activity["details"].clone(),
                activity["assets"]["large_image"].clone(),
            )
        };

        let cover = json!("https://example.com/1.jpg");
        assert_eq!(shown(receive(&mut server)?), (json!("First"), cover));
        send(&mut server, 1, &json!({"evt": "ERROR"}))?;
        assert_eq!(shown(receive(&mut server)?), (json!("First"), Value::Null));

        let second = song("Second", "https://example.com/2.jpg");
        Presence::publish(&mut presence, None, &second, 0., 120., 1.);
        let cover = json!("https://example.com/2.jpg");
        assert_eq!(shown(receive(&mut server)?), (json!("Second"), cover));

        let long = format!("https://example.com/{}", "a".repeat(MAX_COVER_LENGTH));
        Presence::publish(&mut presence, None, &song("Third", &long), 0., 120., 1.);
        assert_eq!(shown(receive(&mut server)?), (json!("Third"), Value::Null));
        drop(presence);
        receive(&mut server)?;
        task.join().unwrap()
    }

    #[test]
    fn pausing_clears_activity_without_closing_the_ipc_session() -> io::Result<()> {
        let track1: Track = serde_json::from_value(json!({
            "id": "a", "title": "First Song", "artist": "Artist A"
        }))?;
        let track2: Track = serde_json::from_value(json!({
            "id": "b", "title": "Second Song", "artist": "Artist B"
        }))?;
        let worker = Arc::new(Worker {
            application_id: None,
            wake: Waker::new()?,
            state: Mutex::new(Desired::Clear),
        });
        let mut presence = Some(Presence(worker.clone()));
        Presence::publish(&mut presence, None, &track1, 10., 120., 1.);
        let (mut client, mut server) = IpcStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        let task = std::thread::spawn(move || worker.session(&mut client));

        accept(&mut server)?;

        let first = receive(&mut server)?;
        assert_eq!(first["args"]["activity"]["details"], "First Song");

        Presence::clear(&mut presence);
        let paused = receive(&mut server)?;
        assert_eq!(paused["args"].get("activity"), Some(&Value::Null));
        assert!(presence.is_some());

        // Resuming or switching tracks reuses the same IPC session without re-handshaking.
        Presence::publish(&mut presence, None, &track2, 0., 200., 1.);
        let resumed = receive(&mut server)?;
        assert_eq!(resumed["args"]["activity"]["details"], "Second Song");
        assert_eq!(resumed["args"]["activity"]["state"], "Artist B");

        // Clearing then dropping shuts down without sending a duplicate null payload.
        Presence::clear(&mut presence);
        let cleared = receive(&mut server)?;
        assert_eq!(cleared["args"].get("activity"), Some(&Value::Null));
        drop(presence);
        task.join().unwrap()
    }

    #[test]
    fn live_or_zero_duration_omits_end_timestamp() -> io::Result<()> {
        let track: Track = serde_json::from_value(json!({
            "id": "live0000001", "title": "24/7 Radio", "artist": "Station"
        }))?;
        let worker = Arc::new(Worker {
            application_id: None,
            wake: Waker::new()?,
            state: Mutex::new(Desired::Clear),
        });
        let mut presence = Some(Presence(worker.clone()));
        Presence::publish(&mut presence, None, &track, 45., 0., 1.);
        let (mut client, mut server) = IpcStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        let task = std::thread::spawn(move || worker.session(&mut client));
        accept(&mut server)?;

        let live = receive(&mut server)?;
        let timestamps = &live["args"]["activity"]["timestamps"];
        assert!(timestamps["start"].as_i64().is_some());
        assert!(timestamps.get("end").is_none());

        Presence::publish(&mut presence, None, &track, 45., 1., 1.);
        let bounded = receive(&mut server)?;
        let bounded_timestamps = &bounded["args"]["activity"]["timestamps"];
        let start = bounded_timestamps["start"].as_i64().unwrap();
        assert_eq!(bounded_timestamps["end"], start + 1);

        drop(presence);
        receive(&mut server)?;
        task.join().unwrap()
    }

    #[test]
    fn single_character_fields_are_padded_to_discord_minimum_length() {
        for sample in ["X", "7", "愛"] {
            let value = field(sample);
            assert!(value.chars().count() >= 2, "{sample:?} -> {value:?}");
            assert!(value.starts_with(sample));
        }
        assert_eq!(field("AB"), "AB");
        assert_eq!(field("   "), "");
    }

    #[test]
    fn long_fields_fill_discords_limit_in_any_script() {
        for (sample, kept) in [("a", 128), ("я", 128), ("愛", 128), ("🎵", 64)] {
            assert_eq!(field(&sample.repeat(200)), sample.repeat(kept));
            assert_eq!(field(&sample.repeat(kept)), sample.repeat(kept));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_connect_checks_flatpak_and_snap_socket_directories() -> io::Result<()> {
        use std::os::unix::net::UnixListener;

        for subdir in ["app/com.discordapp.Discord", "snap.discord"] {
            let root = std::env::temp_dir().join(format!(
                "yt-music-discord-test-{}-{}",
                std::process::id(),
                subdir.replace('/', "_")
            ));
            let _ = std::fs::remove_dir_all(&root);
            let socket_dir = root.join(subdir);
            std::fs::create_dir_all(&socket_dir)?;
            let _listener = UnixListener::bind(socket_dir.join("discord-ipc-0"))?;
            let connected = connect_in(&ipc_directories(root.clone()));
            let _ = std::fs::remove_dir_all(&root);
            assert!(
                connected.is_ok(),
                "expected connect_in to find socket under {subdir}"
            );
        }
        Ok(())
    }
}
