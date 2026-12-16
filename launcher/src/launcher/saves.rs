//! Copy the game save out to a zip, and put a zip back, before the game is open.
//! Picture settings are not part of the save.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

const MAX_FILES: usize = 10_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    exe: [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snap: HANDLE, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snap: HANDLE, entry: *mut ProcessEntry) -> i32;
}

pub(super) fn game_is_open() -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(0x2, 0);
        if snap.is_null() || snap == (-1isize as HANDLE) {
            return false;
        }
        let mut entry = std::mem::zeroed::<ProcessEntry>();
        entry.size = std::mem::size_of::<ProcessEntry>() as u32;
        let mut open = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let n = entry.exe.iter().position(|&c| c == 0).unwrap_or(entry.exe.len());
                let name = String::from_utf16_lossy(&entry.exe[..n]);
                if name.eq_ignore_ascii_case("darner.exe") || name.eq_ignore_ascii_case("game_scarlett_master.exe") {
                    open = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        open
    }
}

fn data_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA").ok_or("The user folder was not found.")?;
    Ok(PathBuf::from(local).join("leila-engine").join("data"))
}

fn save_root() -> Result<PathBuf, String> {
    let data = data_dir()?;
    let mut found: Vec<PathBuf> = Vec::new();
    if data.is_dir() {
        for entry in fs::read_dir(&data).map_err(|_| "The save folder could not be read.".to_owned())? {
            let entry = entry.map_err(|_| "The save folder could not be read.".to_owned())?;
            if entry.file_type().map(|k| k.is_dir()).unwrap_or(false) {
                found.push(entry.path());
            }
        }
    }
    found
        .into_iter()
        .filter(|p| p.join("saves").is_dir())
        .max_by_key(|p| fs::metadata(p.join("saves")).and_then(|m| m.modified()).ok())
        .ok_or_else(|| "There is no save yet. Play and save in the game first.".to_owned())
}

fn files_under(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) -> Result<(), String> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).map_err(|_| "The save could not be read.".to_owned())? {
            let entry = entry.map_err(|_| "The save could not be read.".to_owned())?;
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if out.len() >= MAX_FILES {
                return Err("The save is too large to copy.".to_owned());
            }
            let rel = path.strip_prefix(dir).map_err(|_| "The save could not be read.".to_owned())?;
            let mut name = prefix.to_owned();
            for part in rel.components() {
                name.push('/');
                name.push_str(&part.as_os_str().to_string_lossy());
            }
            let bytes = fs::read(&path).map_err(|_| "The save could not be read.".to_owned())?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err("The save is too large to copy.".to_owned());
            }
            out.push((name, bytes));
        }
    }
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn pack(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut local = Vec::new();
    let mut central = Vec::new();
    let mut offsets = Vec::new();
    for (name, bytes) in files {
        let name_bytes = name.as_bytes();
        offsets.push(local.len() as u32);
        let crc = crc32(bytes);
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        local.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name_bytes);
        local.extend_from_slice(bytes);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offsets.last().copied().unwrap_or(0).to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let mut out = local;
    let central_at = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_at.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn read_u16(bytes: &[u8], at: usize) -> Result<u16, String> {
    let end = at + 2;
    let raw: [u8; 2] = bytes.get(at..end).ok_or("That file does not contain a save.")?.try_into().unwrap();
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, String> {
    let end = at + 4;
    let raw: [u8; 4] = bytes.get(at..end).ok_or("That file does not contain a save.")?.try_into().unwrap();
    Ok(u32::from_le_bytes(raw))
}

fn safe_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.starts_with(['/', '\\']) || name.contains(':') {
        return Err("That file does not contain a save.".to_owned());
    }
    if name.split(['/', '\\']).any(|part| part == ".." || part == ".") {
        return Err("That file does not contain a save.".to_owned());
    }
    Ok(())
}

fn unpack(bytes: &[u8], dest: &Path) -> Result<(), String> {
    if bytes.len() < 22 {
        return Err("That file does not contain a save.".to_owned());
    }
    let start = bytes.len().saturating_sub(22 + 65_535);
    let eocd = bytes[start..]
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .map(|i| start + i)
        .ok_or("That file does not contain a save.")?;
    let count = read_u16(bytes, eocd + 10)? as usize;
    let central_at = read_u32(bytes, eocd + 16)? as usize;
    if count > MAX_FILES {
        return Err("The save is too large to copy.".to_owned());
    }
    let mut at = central_at;
    let mut total = 0u64;
    fs::create_dir_all(dest).map_err(|_| "The save could not be written.".to_owned())?;
    for _ in 0..count {
        if read_u32(bytes, at)? != 0x0201_4b50 {
            return Err("That file does not contain a save.".to_owned());
        }
        let method = read_u16(bytes, at + 10)?;
        let size = read_u32(bytes, at + 20)? as u64;
        let name_len = read_u16(bytes, at + 28)? as usize;
        let extra_len = read_u16(bytes, at + 30)? as usize;
        let comment_len = read_u16(bytes, at + 32)? as usize;
        let local_at = read_u32(bytes, at + 42)? as usize;
        let name_bytes = bytes.get(at + 46..at + 46 + name_len).ok_or("That file does not contain a save.")?;
        let name = String::from_utf8(name_bytes.to_vec()).map_err(|_| "That file does not contain a save.".to_owned())?;
        at += 46 + name_len + extra_len + comment_len;
        if name.ends_with('/') {
            continue;
        }
        safe_name(&name)?;
        if method != 0 {
            return Err("compressed".to_owned());
        }
        total += size;
        if total > MAX_BYTES {
            return Err("The save is too large to copy.".to_owned());
        }
        if read_u32(bytes, local_at)? != 0x0403_4b50 {
            return Err("That file does not contain a save.".to_owned());
        }
        let local_name = read_u16(bytes, local_at + 26)? as usize;
        let local_extra = read_u16(bytes, local_at + 28)? as usize;
        let data_at = local_at + 30 + local_name + local_extra;
        let data = bytes.get(data_at..data_at + size as usize).ok_or("That file does not contain a save.")?;
        let path = dest.join(name.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| "The save could not be written.".to_owned())?;
        }
        fs::write(&path, data).map_err(|_| "The save could not be written.".to_owned())?;
    }
    Ok(())
}

fn extract_with_tar(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|_| "The save could not be written.".to_owned())?;
    let status = std::process::Command::new("tar.exe")
        .arg("-xf")
        .arg(src)
        .arg("-C")
        .arg(dest)
        .status()
        .map_err(|_| "That file does not contain a save.".to_owned())?;
    if status.success() {
        Ok(())
    } else {
        Err("That file does not contain a save.".to_owned())
    }
}

fn find_saves(extracted: &Path) -> Result<PathBuf, String> {
    let direct = extracted.join("saves");
    if direct.is_dir() && has_file(&direct) {
        return Ok(direct);
    }
    if let Ok(entries) = fs::read_dir(extracted) {
        for entry in entries.flatten() {
            let path = entry.path();
            let nested = path.join("saves");
            if nested.is_dir() && has_file(&nested) {
                return Ok(nested);
            }
        }
    }
    if has_file(extracted) {
        return Ok(extracted.to_path_buf());
    }
    Err("That file does not contain a save.".to_owned())
}

fn has_file(dir: &Path) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                return true;
            }
        }
    }
    false
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|_| "The save could not be written.".to_owned())?;
    let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = pending.pop() {
        for entry in fs::read_dir(&src).map_err(|_| "The save could not be written.".to_owned())? {
            let entry = entry.map_err(|_| "The save could not be written.".to_owned())?;
            let path = entry.path();
            let goal = dst.join(entry.file_name());
            if path.is_dir() {
                fs::create_dir_all(&goal).map_err(|_| "The save could not be written.".to_owned())?;
                pending.push((path, goal));
            } else {
                fs::copy(&path, &goal).map_err(|_| "The save could not be written.".to_owned())?;
            }
        }
    }
    Ok(())
}

pub(super) fn export_to(dest: &Path) -> Result<(), String> {
    if game_is_open() {
        return Err("Close the game first. The save can be copied only while it is closed.".to_owned());
    }
    let root = save_root()?;
    let saves = root.join("saves");
    let mut files = Vec::new();
    files_under(&saves, "saves", &mut files)?;
    if files.is_empty() {
        return Err("There is no save yet. Play and save in the game first.".to_owned());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|_| "The save file could not be written.".to_owned())?;
    }
    let mut out = fs::File::create(dest).map_err(|_| "The save file could not be written.".to_owned())?;
    out.write_all(&pack(&files)).map_err(|_| "The save file could not be written.".to_owned())?;
    Ok(())
}

pub(super) fn import_from(src: &Path) -> Result<(), String> {
    if game_is_open() {
        return Err("Close the game first. The save can be copied only while it is closed.".to_owned());
    }
    let bytes = fs::read(src).map_err(|_| "That file could not be read.".to_owned())?;
    let root = save_root().or_else(|_| {
        let data = data_dir()?;
        fs::create_dir_all(&data).map_err(|_| "The save could not be written.".to_owned())?;
        Err("There is no save yet. Play once so the game can make its save folder, then import.".to_owned())
    })?;
    let staging = root.join("saves-incoming");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|_| "The save could not be written.".to_owned())?;
    }
    match unpack(&bytes, &staging) {
        Ok(()) => {}
        Err(err) if err == "compressed" => {
            let _ = fs::remove_dir_all(&staging);
            extract_with_tar(src, &staging)?;
        }
        Err(err) => return Err(err),
    }
    let incoming = find_saves(&staging)?;
    let live = root.join("saves");
    let backup = root.join("saves-previous");
    if backup.exists() {
        fs::remove_dir_all(&backup).map_err(|_| "The previous save could not be moved aside.".to_owned())?;
    }
    if live.exists() {
        fs::rename(&live, &backup).map_err(|_| "The current save could not be moved aside.".to_owned())?;
    }
    if let Err(err) = copy_tree(&incoming, &live) {
        if backup.exists() && !live.exists() {
            let _ = fs::rename(&backup, &live);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_zip_round_trips_and_a_parent_path_is_refused() {
        let dir = std::env::temp_dir().join(format!("stitch-save-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let packed = pack(&[
            ("saves/slot/story.bin".into(), b"progress".to_vec()),
            ("saves/slot/note.txt".into(), b"hello".to_vec()),
        ]);
        let extracted = dir.join("in");
        unpack(&packed, &extracted).unwrap();
        let found = find_saves(&extracted).unwrap();
        assert_eq!(fs::read(found.join("slot").join("story.bin")).unwrap(), b"progress");
        let escaped = pack(&[("../outside.txt".into(), b"no".to_vec())]);
        assert!(unpack(&escaped, &dir.join("bad")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
