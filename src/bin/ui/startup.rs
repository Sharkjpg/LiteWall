use std::{io, os::windows::ffi::OsStrExt};
use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("LiteWall");

fn command() -> io::Result<Vec<u16>> {
    let exe = std::env::current_exe()?.with_file_name("litewalld.exe");
    Ok(std::iter::once(34)
        .chain(exe.as_os_str().encode_wide())
        .chain([34, 0])
        .collect())
}

pub fn enabled() -> io::Result<bool> {
    let mut buf = [0u16; 32768];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    result.ok()?;
    Ok(buf[..size as usize / 2] == command()?)
}

pub fn set(on: bool) -> io::Result<()> {
    if on {
        let cmd = command()?;
        if cmd.len() > 260 {
            return Err(io::Error::other("Move LiteWall to a shorter path."));
        }
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ.0,
                Some(cmd.as_ptr().cast()),
                (cmd.len() * 2) as u32,
            )
            .ok()?;
        }
    } else if enabled()? {
        unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME).ok()?;
        }
    }
    Ok(())
}
