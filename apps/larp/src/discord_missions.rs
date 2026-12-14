//! Read-only GTA VI mission telemetry, opt-in and limited to the known image.
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(2);
const THREAD_TABLE: usize = 0x09DF7858;
const THREAD_COUNT: usize = THREAD_TABLE + 8;
const THREAD_STATE: usize = 0x344;
const THREAD_ID: usize = 0x348;
const SCRIPT_HASH: usize = 0x2B8;
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
#[path = "../../../shared/discord_mission_catalog.rs"]
mod catalog;
const MAX_THREADS: u16 = 4096;

// Layout: VISE's 1.0.2.1 script engine notes and zones/pathfind/scripts notes.
// Only live, uniquely identified missions are reported by name in the launcher.
#[derive(Debug, PartialEq, Eq)]
enum Mission {
    Off,
    Unidentified,
    Id(u32),
}

trait Memory {
    fn read<const N: usize>(&self, address: usize) -> Option<[u8; N]>;
}

fn snapshot(mem: &impl Memory, base: usize, flag_rva: usize) -> Option<Mission> {
    let flag = base.checked_add(flag_rva)?;
    if mem.read::<1>(flag)?[0] == 0 {
        return Some(Mission::Off);
    }
    let resolve = || -> Option<u32> {
        let table_addr = base.checked_add(THREAD_TABLE)?;
        let count_addr = base.checked_add(THREAD_COUNT)?;
        let table = usize::from_le_bytes(mem.read(table_addr)?);
        let count = u16::from_le_bytes(mem.read(count_addr)?);
        if table < 0x10000 || count == 0 || count > MAX_THREADS {
            return None;
        }
        let mut mission = None;
        for index in 0..usize::from(count) {
            let thread = usize::from_le_bytes(mem.read(table.checked_add(index * 8)?)?);
            if thread < 0x10000 || mem.read::<1>(thread.checked_add(THREAD_STATE)?)?[0] != 2 {
                continue;
            }
            let thread_id = u32::from_le_bytes(mem.read(thread.checked_add(THREAD_ID)?)?);
            if thread_id == 0 {
                continue;
            }
            let id = u32::from_le_bytes(mem.read(thread.checked_add(SCRIPT_HASH)?)?);
            if catalog::label_for_script(id).is_none() {
                continue;
            }
            if mission.is_some_and(|previous| previous != id) {
                return None;
            }
            mission = Some(id);
        }
        if mem.read::<8>(table_addr)? != table.to_le_bytes()
            || mem.read::<2>(count_addr)? != count.to_le_bytes()
        {
            return None;
        }
        mission
    };
    let id = resolve();
    if mem.read::<1>(flag)?[0] == 0 {
        return Some(Mission::Off);
    }
    Some(id.map_or(Mission::Unidentified, Mission::Id))
}

struct CurrentProcess;

impl Memory for CurrentProcess {
    fn read<const N: usize>(&self, address: usize) -> Option<[u8; N]> {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ReadProcessMemory(
                process: isize,
                address: *const c_void,
                buffer: *mut c_void,
                size: usize,
                read: *mut usize,
            ) -> i32;
        }
        let mut buffer = [0; N];
        let mut received = 0;
        // SAFETY: -1 is the current process pseudo-handle. The kernel copies only
        // readable bytes into the bounded buffer and returns failure for invalid pages.
        let ok = unsafe {
            ReadProcessMemory(
                -1,
                address as *const c_void,
                buffer.as_mut_ptr().cast(),
                N,
                &mut received,
            )
        };
        (ok != 0 && received == N).then_some(buffer)
    }
}

pub struct Reporter {
    _live: Sender<()>,
}

pub fn start(hash: &str, base: usize) -> Option<Reporter> {
    if !hash.eq_ignore_ascii_case(BUILD)
        || std::env::var("VODKA_DISCORD_MISSIONS").as_deref() != Ok("1")
    {
        return None;
    }
    // The hooks table is keyed by the exact validated Xbox 1.0.2.1 image hash.
    let flag_rva = larp_game::hooks::hooks(hash)?
        .weather
        .as_ref()?
        .globals
        .on_mission_flag;
    let (live, stop) = mpsc::channel();
    std::thread::Builder::new()
        .name("vodka-presence-missions".into())
        .spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(INTERVAL) {
                match snapshot(&CurrentProcess, base, flag_rva) {
                    Some(Mission::Unidentified) => println!("VODKA_MISSION/1 active"),
                    Some(Mission::Id(id)) => println!("VODKA_MISSION/1 {id:08x}"),
                    Some(Mission::Off) | None => println!("VODKA_MISSION/1 off"),
                }
            }
        })
        .ok()?;
    Some(Reporter { _live: live })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Mock(BTreeMap<usize, u8>);
    impl Mock {
        fn write(&mut self, address: usize, bytes: &[u8]) {
            self.0.extend(
                bytes
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(i, b)| (address + i, b)),
            );
        }
    }
    impl Memory for Mock {
        fn read<const N: usize>(&self, address: usize) -> Option<[u8; N]> {
            let mut bytes = [0; N];
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = *self.0.get(&(address + i))?;
            }
            Some(bytes)
        }
    }
    #[test]
    fn only_running_unambiguous_mission_counts() {
        let mut mem = Mock::default();
        let table = 0x20000usize;
        let thread = 0x30000usize;
        let other = 0x40000usize;
        mem.write(32, &[0]);
        assert_eq!(snapshot(&mem, 0, 32), Some(Mission::Off));
        mem.write(32, &[1]);
        assert_eq!(snapshot(&mem, 0, 32), Some(Mission::Unidentified));
        mem.write(THREAD_TABLE, &table.to_le_bytes());
        mem.write(THREAD_COUNT, &2u16.to_le_bytes());
        for (i, (t, state, id)) in [
            (thread, 2, catalog::joaat("gone_fishing")),
            (other, 7, catalog::joaat("slam_dunk")),
        ]
        .into_iter()
        .enumerate()
        {
            mem.write(table + i * 8, &t.to_le_bytes());
            mem.write(t + THREAD_STATE, &[state]);
            mem.write(t + THREAD_ID, &1u32.to_le_bytes());
            mem.write(t + SCRIPT_HASH, &id.to_le_bytes());
        }
        assert_eq!(
            snapshot(&mem, 0, 32),
            Some(Mission::Id(catalog::joaat("gone_fishing")))
        );
        mem.write(other + THREAD_STATE, &[2]);
        assert_eq!(snapshot(&mem, 0, 32), Some(Mission::Unidentified));
    }
}
