//! Python module: `orchestrator/resources.py`.
//!
//! Whether this computer has room for more work.

use std::fs;
use std::io;
use std::path::Path;

use nix::sys::statvfs::statvfs;
use nix::unistd::{SysconfVar, sysconf};

use crate::config::Concurrency;

/// The reason to start nothing new right now, or None.
pub fn pressure(limits: &Concurrency, disk: &Path) -> io::Result<Option<String>> {
    let cpus = match sysconf(SysconfVar::_NPROCESSORS_ONLN) {
        Ok(Some(count)) if count > 0 => count as f64,
        _ => 1.0,
    };
    let load = load_average()? / cpus;
    if load > limits.max_load_per_cpu {
        return Ok(Some(format!("CPU load is {load:.1} per core")));
    }
    let free = mem_available()?;
    if let Some(free) = free {
        if free < limits.min_free_memory_mb {
            return Ok(Some(format!("only {free} MB memory available")));
        }
    }
    let space = disk_free_mb(disk)?;
    if space < limits.min_free_disk_mb {
        return Ok(Some(format!("only {space} MB disk space free")));
    }
    Ok(None)
}

fn load_average() -> io::Result<f64> {
    let mut loads = [0.0_f64; 3];
    let read = unsafe { nix::libc::getloadavg(loads.as_mut_ptr(), 3) };
    if read >= 0 {
        return Ok(loads[0]);
    }
    let error = io::Error::last_os_error();
    let text = fs::read_to_string("/proc/loadavg")?;
    match text
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
    {
        Some(load) => Ok(load),
        None => Err(error),
    }
}

fn mem_available() -> io::Result<Option<i64>> {
    let text = fs::read_to_string("/proc/meminfo")?;
    for line in text.lines() {
        if line.contains("MemAvailable") {
            let mut parts = line.split_whitespace();
            let _name = parts.next();
            let Some(value) = parts.next() else {
                continue;
            };
            let kb = value.parse::<i64>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, format!("bad meminfo value: {value}"))
            })?;
            return Ok(Some(kb / 1024));
        }
    }
    Ok(None)
}

fn disk_free_mb(disk: &Path) -> io::Result<i64> {
    let stats = statvfs(disk).map_err(|error| {
        io::Error::from_raw_os_error(error as i32)
    })?;
    let free = stats.blocks_available() as u128 * stats.fragment_size() as u128;
    Ok((free / (1024 * 1024)) as i64)
}
