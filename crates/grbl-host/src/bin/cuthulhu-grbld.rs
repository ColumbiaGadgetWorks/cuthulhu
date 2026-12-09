// SPDX-License-Identifier: GPL-3.0-or-later
//! The GRBL listener daemon: LightBurn connects to it as a GRBL device over TCP, and it cuts.

use std::path::PathBuf;
use std::sync::Arc;

use driver_core::DeviceBackendFactory;
use driver_registry::HardwareBackendFactory;
use grbl_host::config::Config;
use grbl_host::dryrun::FileFactory;
use grbl_host::server::Daemon;

const USAGE: &str = "usage: cuthulhu-grbld [--config <path>] [--listen <addr:port>] [--dry-run | --output <file>]";

fn main() {
    let mut args = std::env::args().skip(1);
    let mut config_path = PathBuf::from("/etc/cuthulhu/grbld.toml");
    let mut config_given = false;
    let mut listen = None;
    let mut output: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                config_path = PathBuf::from(args.next().unwrap_or_else(|| fail("--config needs a path")));
                config_given = true;
            }
            "--listen" => listen = Some(args.next().unwrap_or_else(|| fail("--listen needs an address"))),
            "--dry-run" => { output.get_or_insert_with(|| PathBuf::from("cuthulhu-grbld-dry-run.bin")); }
            "--output" => output = Some(PathBuf::from(args.next().unwrap_or_else(|| fail("--output needs a path")))),
            "-h" | "--help" => { println!("{USAGE}"); return; }
            other => fail(&format!("unknown argument `{other}`\n{USAGE}")),
        }
    }

    // The default path may be absent (a dry run on a laptop); a path someone named may not.
    let mut config = if config_given || config_path.exists() {
        Config::load(&config_path).unwrap_or_else(|e| fail(&format!("{}: {e}", config_path.display())))
    } else {
        Config::default()
    };
    if let Some(l) = listen { config.listen = l; }

    let factory: Arc<dyn DeviceBackendFactory> = match &output {
        Some(path) => Arc::new(FileFactory::new(&config.machine, path)
            .unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())))),
        None => Arc::new(HardwareBackendFactory),
    };
    let daemon = Daemon::bind(&config, factory).unwrap_or_else(|e| fail(&e));
    match &output {
        Some(path) => eprintln!("cuthulhu-grbld: listening on {} (dry run: bytes go to {})", daemon.local_addr(), path.display()),
        None => eprintln!("cuthulhu-grbld: listening on {} for a {}", daemon.local_addr(), config.machine),
    }
    daemon.serve();
}

fn fail(message: &str) -> ! {
    eprintln!("cuthulhu-grbld: {message}");
    std::process::exit(1);
}
