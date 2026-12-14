//! Optional Discord Rich Presence over the desktop client's local IPC pipe.
//! No credentials or web requests. Optional mission metadata is allowlisted.

pub fn valid_application_id(id: &str) -> bool {
    (17..=20).contains(&id.len())
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && id.parse::<u64>().is_ok_and(|value| value != 0)
}

#[cfg(any(windows, test))]
#[path = "../../../shared/discord_mission_catalog.rs"]
mod catalog;

#[cfg(any(windows, test))]
fn mission_state(line: &str) -> Option<Option<&'static str>> {
    let raw = line.strip_prefix("VODKA_MISSION/1 ")?;
    let label = match raw {
        "off" => return Some(None),
        "active" => "Em missão",
        id if id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let hash = u32::from_str_radix(id, 16).ok()?;
            catalog::label_for_script(hash).unwrap_or("Em missão")
        }
        _ => return None,
    };
    Some(Some(label))
}

#[cfg(test)]
#[test]
fn accepts_only_mission_catalog_names_and_strict_events() {
    assert_eq!(
        mission_state("VODKA_MISSION/1 3c9b93b4"),
        Some(Some("Em missão"))
    );
    assert_eq!(
        mission_state(&format!(
            "VODKA_MISSION/1 {:08x}",
            catalog::joaat("gone_fishing")
        )),
        Some(Some("Missão: Gone Fishing"))
    );
    assert_eq!(
        mission_state("VODKA_MISSION/1 active"),
        Some(Some("Em missão"))
    );
    assert_eq!(mission_state("VODKA_MISSION/1 off"), Some(None));
    assert_eq!(mission_state("VODKA_MISSION/1 anything else"), None);
}

#[cfg(windows)]
mod desktop {
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Write},
        os::windows::io::AsRawHandle,
        sync::{
            Arc, Mutex,
            mpsc::{self, Receiver, RecvTimeoutError, Sender},
        },
        thread,
        time::{Duration, Instant},
    };

    use serde_json::{Value, json};
    use windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};

    const HANDSHAKE: u32 = 0;
    const FRAME: u32 = 1;
    const CLOSE: u32 = 2;
    const PING: u32 = 3;
    const PONG: u32 = 4;
    const MAX_PAYLOAD: usize = 64 * 1024;
    const RETRY: Duration = Duration::from_secs(3);
    const POLL: Duration = Duration::from_millis(100);
    const MISSION_TTL: Duration = Duration::from_secs(7);
    const MIN_UPDATE: Duration = Duration::from_secs(3);
    type MissionStatus = Mutex<Option<(Instant, Option<&'static str>)>>;

    // Dropping the sole sender signals cancellation, including on early returns.
    pub struct Presence {
        _running: Sender<()>,
        mission: Arc<MissionStatus>,
    }

    impl Presence {
        pub fn start(id: &str, pid: u32, started: u64) -> Option<Self> {
            if !super::valid_application_id(id) {
                return None;
            }
            let id = id.to_owned();
            let (running, stop) = mpsc::channel();
            let mission = Arc::new(MissionStatus::default());
            let status = Arc::clone(&mission);
            thread::Builder::new()
                .name("discord-presence".into())
                .spawn(move || run(&id, pid, started, &stop, &status))
                .ok()?;
            Some(Self {
                _running: running,
                mission,
            })
        }

        pub fn record_mission(&self, line: &str) {
            if let Some(state) = super::mission_state(line)
                && let Ok(mut last) = self.mission.lock()
            {
                *last = Some((Instant::now(), state));
            }
        }
    }

    fn packet(op: u32, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(8 + body.len());
        bytes.extend_from_slice(&op.to_le_bytes());
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    fn send(pipe: &mut impl Write, op: u32, payload: &Value) -> io::Result<()> {
        pipe.write_all(&packet(op, &serde_json::to_vec(payload)?))
    }

    fn take_frame(buf: &mut Vec<u8>) -> io::Result<Option<(u32, Vec<u8>)>> {
        if buf.len() < 8 {
            return Ok(None);
        }
        let op = u32::from_le_bytes(buf[..4].try_into().unwrap());
        let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
        if len > MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Discord IPC frame too large",
            ));
        }
        if buf.len() < 8 + len {
            return Ok(None);
        }
        let body = buf[8..8 + len].to_vec();
        buf.drain(..8 + len);
        Ok(Some((op, body)))
    }

    fn take_message(pipe: &mut File, buf: &mut Vec<u8>) -> io::Result<Option<(u32, Vec<u8>)>> {
        if let Some(frame) = take_frame(buf)? {
            return Ok(Some(frame));
        }
        let mut available = 0;
        // SAFETY: the File owns this handle and available is valid writable storage.
        unsafe {
            PeekNamedPipe(
                HANDLE(pipe.as_raw_handle()),
                None,
                0,
                None,
                Some(&mut available),
                None,
            )
            .map_err(io::Error::other)?;
        }
        if available == 0 {
            return Ok(None);
        }
        let mut bytes = [0u8; 4096];
        let len = bytes.len().min(available as usize);
        let read = pipe.read(&mut bytes[..len])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&bytes[..read]);
        take_frame(buf)
    }

    fn activity(pid: u32, started: Option<u64>, state: Option<&str>, sequence: u64) -> Value {
        let value = started.map(|start| {
            let mut card = json!({
                "type": 0,
                "details": "Port VODKA",
            "assets": { "large_image": "gta-vi-cover", "large_text": "Grand Theft Auto VI" },
                "timestamps": { "start": start }
            });
            if let Some(state) = state {
                card["state"] = json!(state);
            }
            card
        });
        json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": pid, "activity": value },
            "nonce": format!("vodka-{sequence}")
        })
    }

    fn stopped(stop: &Receiver<()>, delay: Duration) -> bool {
        !matches!(stop.recv_timeout(delay), Err(RecvTimeoutError::Timeout))
    }

    fn run(id: &str, pid: u32, started: u64, stop: &Receiver<()>, mission: &MissionStatus) {
        loop {
            for index in 0..10 {
                if stopped(stop, Duration::ZERO) {
                    return;
                }
                let path = format!(r"\\.\pipe\discord-ipc-{index}");
                if let Ok(mut pipe) = OpenOptions::new().read(true).write(true).open(path)
                    && session(&mut pipe, id, pid, started, stop, mission).is_ok()
                {
                    return;
                }
            }
            if stopped(stop, RETRY) {
                return;
            }
        }
    }

    fn session(
        pipe: &mut File,
        id: &str,
        pid: u32,
        started: u64,
        stop: &Receiver<()>,
        mission: &MissionStatus,
    ) -> io::Result<()> {
        send(pipe, HANDSHAKE, &json!({ "v": 1, "client_id": id }))?;
        let mut buf = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut published = false;
        let mut last_state = None;
        let mut last_update = Instant::now();
        let mut sequence = 0;
        loop {
            if stopped(stop, Duration::ZERO) {
                if published {
                    let _ = send(pipe, FRAME, &activity(pid, None, None, sequence));
                }
                return Ok(());
            }
            let state = mission.lock().ok().and_then(|last| {
                last.filter(|(received, _)| received.elapsed() < MISSION_TTL)
                    .and_then(|(_, state)| state)
            });
            if published && state != last_state && last_update.elapsed() >= MIN_UPDATE {
                send(pipe, FRAME, &activity(pid, Some(started), state, sequence))?;
                sequence = sequence.wrapping_add(1);
                last_state = state;
                last_update = Instant::now();
            }
            match take_message(pipe, &mut buf)? {
                Some((PING, body)) => pipe.write_all(&packet(PONG, &body))?,
                Some((CLOSE, _)) => return Err(io::ErrorKind::ConnectionAborted.into()),
                Some((FRAME, body)) => {
                    let message: Value = serde_json::from_slice(&body)?;
                    if message["evt"] == "ERROR" {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    if !published && message["evt"] == "READY" {
                        if stopped(stop, Duration::ZERO) {
                            return Ok(());
                        }
                        send(pipe, FRAME, &activity(pid, Some(started), state, sequence))?;
                        sequence = sequence.wrapping_add(1);
                        last_state = state;
                        last_update = Instant::now();
                        published = true;
                    }
                }
                Some(_) => {}
                None => {
                    if !published && Instant::now() >= deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    // Do not consume the stop signal here: the top of the loop
                    // owns clearing the published state.
                    thread::sleep(POLL);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn publishes_updates_and_clears_with_a_local_pipe() {
            use std::os::windows::io::FromRawHandle;
            use windows::{
                Win32::{
                    Foundation::{ERROR_PIPE_CONNECTED, HANDLE},
                    Storage::FileSystem::PIPE_ACCESS_DUPLEX,
                    System::Pipes::{
                        ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS,
                    },
                },
                core::PCWSTR,
            };

            fn receive(pipe: &mut File, buffer: &mut Vec<u8>) -> (u32, Value) {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some((opcode, body)) = take_message(pipe, buffer).unwrap() {
                        return (opcode, serde_json::from_slice(&body).unwrap());
                    }
                    assert!(Instant::now() < deadline, "timed out waiting for frame");
                    thread::sleep(Duration::from_millis(10));
                }
            }

            let path = format!(r"\\.\pipe\vodka-presence-test-{}", std::process::id());
            let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
            // SAFETY: the path is NUL-terminated; a valid handle is transferred
            // exactly once to File and closed by its destructor.
            let mut server = unsafe {
                let handle = CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    4096,
                    4096,
                    0,
                    None,
                );
                assert!(!handle.is_invalid());
                File::from_raw_handle(handle.0)
            };
            let mut client = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            // SAFETY: both ends of the local test pipe are live, using synchronous I/O.
            let connection = unsafe { ConnectNamedPipe(HANDLE(server.as_raw_handle()), None) };
            if let Err(error) = connection {
                assert_eq!(error.code(), ERROR_PIPE_CONNECTED.to_hresult());
            }
            let (running, stop) = mpsc::channel();
            let (release, hold) = mpsc::channel::<()>();
            let mission = Arc::new(MissionStatus::default());
            let worker_mission = Arc::clone(&mission);
            let worker = thread::spawn(move || {
                session(
                    &mut client,
                    "1234567890123456789",
                    123,
                    456,
                    &stop,
                    &worker_mission,
                )
                .unwrap();
                // Keep the mock client handle open until the server consumes the clear frame.
                let _ = hold.recv_timeout(Duration::from_secs(5));
            });
            let mut buffer = Vec::new();
            let (opcode, hello) = receive(&mut server, &mut buffer);
            assert_eq!(opcode, HANDSHAKE);
            assert_eq!(hello["client_id"], "1234567890123456789");
            send(
                &mut server,
                FRAME,
                &json!({"cmd":"DISPATCH", "evt":"READY"}),
            )
            .unwrap();
            let (opcode, started) = receive(&mut server, &mut buffer);
            assert_eq!(opcode, FRAME);
            assert_eq!(started, activity(123, Some(456), None, 0));
            *mission.lock().unwrap() = Some((Instant::now(), Some("Em missão")));
            let (opcode, mid_game) = receive(&mut server, &mut buffer);
            assert_eq!(opcode, FRAME);
            assert_eq!(mid_game, activity(123, Some(456), Some("Em missão"), 1));
            assert!(mid_game["args"]["activity"].get("buttons").is_none());
            drop(running);
            let (opcode, ended) = receive(&mut server, &mut buffer);
            assert_eq!(opcode, FRAME);
            assert_eq!(ended, activity(123, None, None, 2));
            drop(release);
            worker.join().unwrap();
        }

        #[test]
        fn decodes_fragmented_and_consecutive_frames() {
            let first = packet(FRAME, b"hello");
            let mut buffer = first[..10].to_vec();
            assert!(take_frame(&mut buffer).unwrap().is_none());
            buffer.extend_from_slice(&first[10..]);
            buffer.extend(packet(PING, b"test"));
            assert_eq!(
                take_frame(&mut buffer).unwrap(),
                Some((FRAME, b"hello".to_vec()))
            );
            assert_eq!(
                take_frame(&mut buffer).unwrap(),
                Some((PING, b"test".to_vec()))
            );
            assert!(buffer.is_empty());
        }

        #[test]
        fn rejects_oversized_frames() {
            let mut buffer = vec![0; 4];
            buffer.extend_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
            assert!(take_frame(&mut buffer).is_err());
        }

        #[test]
        fn uses_the_same_pid_to_publish_and_clear() {
            let start = activity(123, Some(456), None, 0);
            let stop = activity(123, None, None, 1);
            assert_eq!(start["args"]["pid"], stop["args"]["pid"]);
            assert_eq!(start["args"]["activity"]["timestamps"]["start"], 456);
            assert_eq!(
                start["args"]["activity"]["assets"]["large_image"],
                "gta-vi-cover"
            );
            assert!(stop["args"]["activity"].is_null());
        }
    }
}

#[cfg(windows)]
pub use desktop::Presence;

#[cfg(not(windows))]
pub struct Presence;

#[cfg(not(windows))]
impl Presence {
    pub fn start(_: &str, _: u32, _: u64) -> Option<Self> {
        None
    }

    pub fn record_mission(&self, _: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_application_ids_without_rounding() {
        for invalid in [
            "",
            "x234567890123456789",
            "0",
            "00000000000000000",
            "18446744073709551616",
            " 123456789012345678",
        ] {
            assert!(!valid_application_id(invalid));
        }
        assert!(valid_application_id("1234567890123456789"));
    }
}
