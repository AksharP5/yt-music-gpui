//! Discord desktop RPC: https://docs.discord.com/developers/topics/rpc

use crate::{
    catalog::Track,
    os::{AsWaitable, IpcStream, Waker, wait_readable},
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    num::NonZeroU64,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RETRY: Duration = Duration::from_secs(5);
const APPLICATION_ID: &str = "1582483954437586968";

pub struct Presence(Arc<Worker>);

struct Worker {
    application_id: Option<NonZeroU64>,
    wake: Waker,
    activity: Mutex<Option<Activity>>,
}

struct Activity {
    title: String,
    artist: String,
    start: i64,
    length: i64,
}

impl Activity {
    fn payload(&self) -> Value {
        let mut activity = json!({
            "type": 2,
            "details": self.title,
            "timestamps": {"start": self.start},
        });
        if !self.artist.is_empty() {
            activity["state"] = json!(self.artist);
        }
        if self.length > 0 {
            activity["timestamps"]["end"] = json!(self.start.saturating_add(self.length));
        }
        activity
    }
}

fn field(text: &str) -> &str {
    text.get(..text.floor_char_boundary(128))
        .unwrap_or_default()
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
        let next = || Activity {
            title: title.to_owned(),
            artist: artist.to_owned(),
            start,
            length,
        };
        if let Some(worker) = presence {
            let mut current = worker.0.current();
            if current.as_ref().is_some_and(|a| {
                a.title == title
                    && a.artist == artist
                    && a.length.abs_diff(length) <= 1
                    && a.start.abs_diff(start) <= 1
            }) {
                return;
            }
            *current = Some(next());
            worker.0.wake.wake();
            return;
        }
        let Ok(wake) = Waker::new() else { return };
        let worker = Arc::new(Worker {
            application_id,
            wake,
            activity: Mutex::new(Some(next())),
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
}

impl Drop for Presence {
    fn drop(&mut self) {
        *self.0.current() = None;
        self.0.wake.wake();
    }
}

impl Worker {
    fn current(&self) -> MutexGuard<'_, Option<Activity>> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        while self.current().is_some() {
            if let Ok(mut socket) = connect()
                && self.session(&mut socket).is_ok()
            {
                return;
            }
            if wait_readable(
                [Some(self.wake.as_waitable())],
                Some(Instant::now() + RETRY),
            )
            .is_err()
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
        loop {
            self.wake.drain()?;
            let activity = self.current().as_ref().map(Activity::payload);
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
            if activity.is_none() {
                return Ok(());
            }
            loop {
                let [changed, readable] = wait_readable(
                    [Some(self.wake.as_waitable()), Some(socket.as_waitable())],
                    None,
                )?;
                if changed {
                    break;
                }
                if readable && receive(socket)?["evt"] == "ERROR" {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
    }
}

fn connect() -> io::Result<IpcStream> {
    #[cfg(unix)]
    let directory = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    #[cfg(windows)]
    let directory = PathBuf::from(r"\\?\pipe");
    (0..10)
        .find_map(|n| IpcStream::connect(directory.join(format!("discord-ipc-{n}"))).ok())
        .ok_or(io::ErrorKind::NotFound.into())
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
            activity: Mutex::new(None),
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
}
