// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP side and the cutter side, joined by one `Controller` behind a mutex.
//!
//! One thread reads the client and answers every line from the controller at once; one runner
//! thread takes finished programs and cuts them. The runner never holds the lock while the cutter
//! works, so acknowledgements keep flowing — LightBurn counts characters against GRBL's 128-byte
//! buffer and stalls if an `ok` is late.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cutplan::preflight::settings_ranges_for;
use cutplan::{plan_cut, PlanOptions};
use driver_core::manager::DeviceManager;
use driver_core::{DeviceBackendFactory, MachineCaps, MachineProfile, Phase};

use crate::config::Config;
use crate::grbl::{Controller, Program, Reported, BANNER, ERR_LINE_OVERFLOW, MAX_LINE};
use crate::job::{build, Mapping};

/// GRBL's real-time commands: acted on wherever they appear in the stream and never answered
/// with `ok`. [doc: GRBL 1.1 interface, https://github.com/gnea/grbl/blob/master/doc/markdown/commands.md, "Realtime commands"]
const RT_STATUS: u8 = b'?';
const RT_HOLD: u8 = b'!';
const RT_RESUME: u8 = b'~';
const RT_RESET: u8 = 0x18;

struct Shared {
    ctl: Mutex<Controller>,
    wake: Condvar,
    /// The connected client's write half. Lines from the reader and messages from the runner
    /// both go through it, one whole line per lock, so they never interleave mid-line.
    client: Mutex<Option<TcpStream>>,
    connected: AtomicBool,
}

impl Shared {
    fn send(&self, lines: &[String]) {
        let mut text = String::new();
        for l in lines { text.push_str(l); text.push_str("\r\n"); }
        self.send_raw(&text);
    }

    fn send_raw(&self, text: &str) {
        if let Some(stream) = self.client.lock().unwrap().as_mut() {
            // A client gone mid-write is noticed by its reader thread; nothing to do here.
            let _ = stream.write_all(text.as_bytes());
        }
    }

    /// `[MSG:…]` is what LightBurn's console shows. Brackets and line breaks would end it early.
    fn message(&self, text: &str) {
        let clean: String = text.chars().map(|c| if matches!(c, '[' | ']' | '\r' | '\n') { ' ' } else { c }).collect();
        self.send(&[format!("[MSG:{clean}]")]);
    }
}

/// A daemon bound to its port, not yet accepting.
pub struct Daemon {
    listener: TcpListener,
    shared: Arc<Shared>,
}

impl Daemon {
    /// Binds the port and starts the runner. Refuses a machine the factory has no driver for,
    /// since every later answer — the bed size in `$$`, the force range — comes from it.
    pub fn bind(config: &Config, factory: Arc<dyn DeviceBackendFactory>) -> Result<Daemon, String> {
        let driver = factory.driver_for(&config.machine)
            .ok_or_else(|| format!("no driver for machine `{}`", config.machine))?;
        let profile = driver.profile().clone();
        let caps = driver.caps();
        drop(driver);
        let mapping = Mapping {
            s_threshold: config.s_threshold,
            s_max: config.s_max,
            max_force: settings_ranges_for(&caps).force.max,
            speed_max: caps.speed_max,
            mm_per_min_per_level: config.speed_mm_per_min_per_level,
            y_axis: config.y_axis,
            y_flip_height_mm: config.y_flip_height_mm,
            tool: config.tool.into(),
        };
        let reported = Reported {
            s_max: config.s_max,
            width_mm: profile.width_mm,
            height_mm: profile.height_mm,
            max_rate: caps.speed_max as f64 * config.speed_mm_per_min_per_level,
        };
        let listener = TcpListener::bind(&config.listen).map_err(|e| format!("cannot listen on {}: {e}", config.listen))?;
        let shared = Arc::new(Shared {
            ctl: Mutex::new(Controller::new(reported, Duration::from_millis(config.quiet_timeout_ms))),
            wake: Condvar::new(),
            client: Mutex::new(None),
            connected: AtomicBool::new(false),
        });
        let runner = Runner {
            shared: shared.clone(),
            factory: factory.clone(),
            manager: None,
            machine: config.machine.clone(),
            device: config.device.clone(),
            profile,
            caps,
            mapping,
        };
        thread::spawn(move || runner.run());
        Ok(Daemon { listener, shared })
    }

    pub fn local_addr(&self) -> SocketAddr { self.listener.local_addr().expect("a bound listener has an address") }

    /// Accept clients forever, one at a time.
    pub fn serve(self) {
        for stream in self.listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if self.shared.connected.swap(true, Ordering::SeqCst) {
                let _ = stream.write_all(b"[MSG:cuthulhu-grbld already has a LightBurn connected; only one at a time]\r\n");
                continue;
            }
            let shared = self.shared.clone();
            thread::spawn(move || {
                client(&shared, stream);
                *shared.client.lock().unwrap() = None;
                shared.connected.store(false, Ordering::SeqCst);
            });
        }
    }
}

fn client(shared: &Shared, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(writer) = stream.try_clone() else { return };
    *shared.client.lock().unwrap() = Some(writer);
    shared.ctl.lock().unwrap().on_connect();
    shared.send_raw(BANNER);

    let mut line: Vec<u8> = Vec::with_capacity(MAX_LINE);
    let mut overflow = false;
    let mut buf = [0u8; 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            match b {
                RT_STATUS => {
                    let report = shared.ctl.lock().unwrap().status_report();
                    shared.send(&[report]);
                }
                RT_HOLD => shared.ctl.lock().unwrap().feed_hold(),
                RT_RESUME => { shared.ctl.lock().unwrap().resume(); shared.wake.notify_all(); }
                RT_RESET => {
                    shared.ctl.lock().unwrap().soft_reset();
                    shared.wake.notify_all();
                    line.clear();
                    overflow = false;
                    shared.send_raw(BANNER);
                }
                // Jog cancel, the override bytes and the rest of the extended set: nothing on a
                // cutter to act on, and none is ever acknowledged.
                0x80..=0xff => {}
                b'\n' => {
                    let reply = if overflow {
                        vec![format!("error:{ERR_LINE_OVERFLOW}")]
                    } else {
                        let text = String::from_utf8_lossy(&line).to_string();
                        shared.ctl.lock().unwrap().line(&text, Instant::now())
                    };
                    shared.send(&reply);
                    shared.wake.notify_all();
                    line.clear();
                    overflow = false;
                }
                b'\r' => {}
                _ if line.len() >= MAX_LINE => overflow = true,
                _ => line.push(b),
            }
        }
    }
}

struct Runner {
    shared: Arc<Shared>,
    factory: Arc<dyn DeviceBackendFactory>,
    /// Spawned on the first program rather than at start, so the daemon comes up with no cutter
    /// plugged in and finds it when there is work.
    manager: Option<Arc<DeviceManager>>,
    machine: String,
    device: String,
    profile: MachineProfile,
    caps: MachineCaps,
    mapping: Mapping,
}

/// How often the runner looks at the quiet timeout and at a running cut.
const TICK: Duration = Duration::from_millis(50);

impl Runner {
    fn run(mut self) {
        loop {
            let program = {
                let mut ctl = self.shared.ctl.lock().unwrap();
                loop {
                    if let Some(p) = ctl.take_program(Instant::now()) { break p; }
                    ctl = self.shared.wake.wait_timeout(ctl, TICK).unwrap().0;
                }
            };
            let result = self.cut(&program);
            if let Err(reason) = &result {
                self.shared.message(reason);
            }
            self.shared.ctl.lock().unwrap().program_done(result);
        }
    }

    fn cut(&mut self, program: &Program) -> Result<(), String> {
        let Some(prog) = build(&program.segments, &self.mapping, &self.machine, &self.profile) else {
            // ponytail: framing and dark programs move nothing. Neither driver can move the head
            // with the tool up on its own — a pass is polylines cut from their first point — so
            // a frame cannot be traced on the cutter. Add a bare-move pass to the Driver trait if
            // framing on the machine itself turns out to matter.
            self.shared.message("No cutting moves in this job, so nothing was sent to the cutter");
            return Ok(());
        };
        let opts = PlanOptions { passes: prog.selections, expect_revision: None, allow_out_of_bounds: false };
        let plan = plan_cut(&prog.passes, &self.profile, &self.caps, &opts).map_err(|e| format!("Not cut: {e}"))?;
        let shared = self.shared.clone();
        let operator_confirms = self.caps.needs_operator_pass_confirm;
        let manager = self.connected()?;
        // `DeviceManager::cut` returns only once the first pass has been sent and the machine
        // has answered that it finished, which on a long pass is minutes. Called here, it would
        // leave nothing watching for Ctrl-X until then; on its own thread, this loop can cancel
        // through `cancel`, which is built to be called while `cut` is still inside the worker.
        let (tx, submitted_rx) = mpsc::channel();
        let (m, passes) = (manager.clone(), plan.cut_passes());
        thread::spawn(move || { let _ = tx.send(m.cut(passes)); });
        let mut submitted = false;
        let mut cancelled = false;
        loop {
            let (generation, hold) = {
                let ctl = shared.ctl.lock().unwrap();
                (ctl.generation, ctl.hold)
            };
            let reset = generation != program.generation;
            let st = manager.status();
            // Only once the job is running: a cancel sent before the worker has picked the job up
            // could land on nothing, and the cut would then run to the end.
            if reset && !cancelled && st.actions.cancel {
                manager.cancel();
                cancelled = true;
            }
            if !submitted {
                match submitted_rx.try_recv() {
                    Ok(Ok(_)) => submitted = true,
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) if reset => return Ok(()),
                    Ok(Err(e)) => return Err(format!("Not cut: {e}")),
                    Err(mpsc::TryRecvError::Disconnected) => return Err("Cut failed: the cutter stopped answering".into()),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            match st.phase {
                // A pass boundary is the one place a Silhouette can be held: its bytes are in the
                // machine's buffer once sent. Resumed here rather than waiting for an operator,
                // because each pass is a LightBurn layer on the same media, not a colour swap.
                Phase::AwaitingColorSwap if !hold && !reset && st.actions.resume => {
                    let _ = manager.resume();
                }
                // A machine that cannot be polled (a Puma) waits for a person to say a pass is
                // done; with nobody at a dialog, the program going on is that word.
                Phase::AwaitingConfirmation if operator_confirms && !hold && !reset && st.actions.confirm => {
                    let _ = manager.confirm_pass_done();
                }
                // Before `cut` has returned, Idle may be the moment before the worker took the
                // job; after, it is this job over, completed or cancelled alike.
                Phase::Idle if submitted => return Ok(()),
                Phase::Failed | Phase::Disconnected if submitted => {
                    if reset { return Ok(()); }
                    let why = st.error.map(|e| e.to_string()).unwrap_or_else(|| "the cutter disconnected".into());
                    return Err(format!("Cut failed: {why}"));
                }
                _ => {}
            }
            thread::sleep(TICK);
        }
    }

    /// The device manager, connected to the configured cutter and ready for a job. A manager that
    /// cannot take one — after a failure, or a cancel whose stop was never confirmed — is
    /// re-opened, as the Cut Host's reconnect does.
    fn connected(&mut self) -> Result<Arc<DeviceManager>, String> {
        let manager = self.manager.get_or_insert_with(|| Arc::new(DeviceManager::spawn(self.factory.clone()).0)).clone();
        let st = manager.status();
        if st.phase == Phase::Idle && st.actions.cut {
            return Ok(manager);
        }
        if st.phase != Phase::Disconnected {
            let _ = manager.disconnect();
        }
        let info = self.factory.list_devices().into_iter()
            .find(|d| d.machine_id == self.machine && (self.device.is_empty() || d.instance_id == self.device))
            .ok_or_else(|| match self.device.as_str() {
                "" => format!("Not cut: no {} cutter is plugged in", self.machine),
                id => format!("Not cut: the cutter {id} is not plugged in"),
            })?;
        manager.connect(info).map_err(|e| format!("Not cut: {e}"))?;
        Ok(manager)
    }
}
