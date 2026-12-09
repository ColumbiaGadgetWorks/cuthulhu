// SPDX-License-Identifier: GPL-3.0-or-later
//! `--dry-run` / `--output`: a cutter that is a file. The real Driver encodes, the real
//! `DeviceManager` drives the session, and the bytes the machine would have been sent are
//! appended to the file, so a dry run differs from a cut only at the Transport.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use driver_core::{DeviceBackendFactory, DeviceInfo, Driver, Transport, TransportError, TransportKind};

pub struct FileFactory {
    machine: String,
    path: PathBuf,
}

impl FileFactory {
    /// Truncates `path` now, so the file holds this run's bytes only.
    pub fn new(machine: &str, path: &Path) -> std::io::Result<FileFactory> {
        File::create(path)?;
        Ok(FileFactory { machine: machine.to_string(), path: path.to_path_buf() })
    }
}

impl DeviceBackendFactory for FileFactory {
    fn list_devices(&self) -> Vec<DeviceInfo> {
        vec![DeviceInfo {
            instance_id: format!("file:{}", self.path.display()),
            machine_id: self.machine.clone(),
            transport: TransportKind::Usb { locator: "dry-run".into() },
            candidate: false,
            host: None,
        }]
    }

    fn driver_for(&self, machine_id: &str) -> Option<Box<dyn Driver + Send>> {
        driver_registry::HardwareBackendFactory.driver_for(machine_id)
    }

    fn open_transport(&self, _info: &DeviceInfo) -> Result<Box<dyn Transport>, TransportError> {
        let file = OpenOptions::new().append(true).open(&self.path).map_err(|e| TransportError::Io(e.to_string()))?;
        Ok(Box::new(FileTransport(file)))
    }
}

struct FileTransport(File);

impl Transport for FileTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, TransportError> {
        self.0.write_all(bytes).map_err(|e| TransportError::Io(e.to_string()))?;
        Ok(bytes.len())
    }

    /// Always "ready" (`0` and the terminator), the answer a cutter gives a status query once it
    /// has finished. [src: inkscape-silhouette silhouette/Graphtec.py L180 (GPL-2.0+)]
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<usize, TransportError> {
        let reply = b"0\x03";
        let n = reply.len().min(buf.len());
        buf[..n].copy_from_slice(&reply[..n]);
        Ok(n)
    }
}
