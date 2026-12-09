// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP side and the cutter side, joined by one `Controller` behind a mutex.
//!
//! One thread reads the client and answers every line from the controller at once; one runner
//! thread takes finished programs and cuts them. The runner never holds the lock while the cutter
//! works, so acknowledgements keep flowing — LightBurn counts characters against GRBL's 128-byte
//! buffer and stalls if an `ok` is late.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cutplan::preflight::settings_ranges_for;
use cutplan::{plan_cut, PlanOptions};
use driver_core::manager::DeviceManager;
use driver_core::{DeviceBackendFactory, MachineCaps, MachineProfile, Phase};

use crate::config::{allowed, Config, Net};
use crate::grbl::{Controller, Program, Reported, BANNER, ERR_LINE_OVERFLOW, MAX_LINE};
use crate::job::{build, Mapping};

/// GRBL's real-time commands: acted on wherever they appear in the stream and never answered
/// with `ok`. [doc: GRBL 1.1 interface, https://github.com/gnea/grbl/blob/master/doc/markdown/commands.md, "Realtime commands"]
const RT_STATUS: u8 = b'?';
const RT_HOLD: u8 = b'!';
const RT_RESUME: u8 = b'~';
const RT_RESET: u8 = 0x18;

/// How long one write to the client may block before it is taken to be gone. Writes happen on
/// the client's own writer thread, so this bounds how much queues up, not who waits.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

struct Shared {
    ctl: Mutex<Controller>,
    wake: Condvar,
    /// The connected client, if any. Lock order: `client` before `ctl`, never the reverse.
    client: Mutex<Option<Client>>,
}

/// The connected client as the rest of the daemon sees it.
struct Client {
    session: u64,
    /// Its writer thread's queue. Lines from the reader and messages from the runner both go
    /// through it, one whole line per send, so they never interleave mid-line and nobody waits
    /// on a slow socket.
    out: mpsc::Sender<String>,
    /// For closing it from outside: a stale client replaced by a new connection.
    stream: TcpStream,
    last_heard: Instant,
}

fn lines(lines: &[String]) -> String {
    let mut text = String::new();
    for l in lines { text.push_str(l); text.push_str("\r\n"); }
    text
}

/// `[MSG:…]` is what LightBurn's console shows. Brackets and line breaks would end it early.
fn msg(text: &str) -> String {
    let clean: String = text.chars().map(|c| if matches!(c, '[' | ']' | '\r' | '\n') { ' ' } else { c }).collect();
    format!("[MSG:{clean}]\r\n")
}

impl Shared {
    /// To whoever is connected now; dropped when nobody is. Never blocks on the socket.
    fn message(&self, text: &str) {
        if let Some(c) = self.client.lock().unwrap().as_ref() {
            let _ = c.out.send(msg(text));
        }
    }
}

/// A daemon bound to its port, not yet accepting.
pub struct Daemon {
    listener: TcpListener,
    shared: Arc<Shared>,
    allow: Vec<Net>,
    client_timeout: Duration,
    stale_client: Duration,
}

impl Daemon {
    /// Binds the port and starts the runner. Refuses a machine the factory has no driver for,
    /// since every later answer — the bed size in `$$`, the force range — comes from it.
    pub fn bind(config: &Config, factory: Arc<dyn DeviceBackendFactory>) -> Result<Daemon, String> {
        let allow = config.allow_list()?;
        let driver = factory.driver_for(&config.machine)
            .ok_or_else(|| format!("no driver for machine `{}`", config.machine))?;
        let profile = driver.profile().clone();
        let caps = driver.caps();
        drop(driver);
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
        });
        let runner = Runner::new(config, factory, shared.clone(), profile, caps);
        thread::spawn(move || runner.run());
        Ok(Daemon {
            listener,
            shared,
            allow,
            client_timeout: Duration::from_millis(config.client_timeout_ms),
            stale_client: Duration::from_millis(config.stale_client_ms),
        })
    }

    pub fn local_addr(&self) -> SocketAddr { self.listener.local_addr().expect("a bound listener has an address") }

    /// Accept clients forever, one at a time.
    pub fn serve(self) {
        for stream in self.listener.incoming() {
            let Ok(stream) = stream else { continue };
            let Ok(peer) = stream.peer_addr() else { continue };
            if !allowed(&self.allow, peer.ip()) {
                eprintln!("cuthulhu-grbld: refused {peer}: not in `allow`");
                refuse(stream, "cuthulhu-grbld does not accept connections from this address");
                continue;
            }
            let mut slot = self.shared.client.lock().unwrap();
            if let Some(current) = slot.as_ref() {
                if current.last_heard.elapsed() < self.stale_client {
                    drop(slot);
                    refuse(stream, "cuthulhu-grbld already has a LightBurn connected; only one at a time");
                    continue;
                }
                // Silent past `stale_client_ms` while LightBurn polls constantly: a laptop that
                // slept or a dropped link. Waiting for its read timeout would leave the operator
                // locked out for no one.
                eprintln!("cuthulhu-grbld: {peer} replaces a client silent for {:.0} s", current.last_heard.elapsed().as_secs_f64());
                let _ = current.stream.shutdown(Shutdown::Both);
            }
            let Some((session, out)) = open_client(&self.shared, &mut slot, &stream, self.client_timeout) else { continue };
            drop(slot);
            let shared = self.shared.clone();
            thread::spawn(move || {
                client(&shared, stream, session, out);
                let mut slot = shared.client.lock().unwrap();
                if slot.as_ref().is_some_and(|c| c.session == session) {
                    *slot = None;
                }
                drop(slot);
                shared.ctl.lock().unwrap().on_disconnect(session);
                shared.wake.notify_all();
            });
        }
    }
}

fn refuse(mut stream: TcpStream, why: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.write_all(msg(why).as_bytes());
}

/// Makes `stream` the client: its writer thread, the controller's new session, the banner.
fn open_client(shared: &Shared, slot: &mut Option<Client>, stream: &TcpStream, timeout: Duration) -> Option<(u64, mpsc::Sender<String>)> {
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok()?;
    let mut writer = stream.try_clone().ok()?;
    let handle = stream.try_clone().ok()?;
    let (out, queue) = mpsc::channel::<String>();
    thread::spawn(move || {
        for text in queue {
            if writer.write_all(text.as_bytes()).is_err() {
                // Its reader sees the shutdown and tidies up.
                let _ = writer.shutdown(Shutdown::Both);
                return;
            }
        }
    });
    let session = shared.ctl.lock().unwrap().on_connect();
    shared.wake.notify_all();
    let _ = out.send(BANNER.to_string());
    *slot = Some(Client { session, out: out.clone(), stream: handle, last_heard: Instant::now() });
    Some((session, out))
}

fn client(shared: &Shared, mut stream: TcpStream, session: u64, out: mpsc::Sender<String>) {
    let send = |text: String| { let _ = out.send(text); };
    let mut line: Vec<u8> = Vec::with_capacity(MAX_LINE);
    let mut overflow = false;
    let mut buf = [0u8; 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                eprintln!("cuthulhu-grbld: closing a client silent past client_timeout_ms");
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            Err(_) => return,
        };
        if let Some(c) = shared.client.lock().unwrap().as_mut().filter(|c| c.session == session) {
            c.last_heard = Instant::now();
        }
        {
            let mut ctl = shared.ctl.lock().unwrap();
            if ctl.session == session { ctl.heard(Instant::now()); }
        }
        for &b in &buf[..n] {
            // Replaced by a newer connection: nothing more from this one counts.
            let mut ctl = shared.ctl.lock().unwrap();
            if ctl.session != session { return; }
            match b {
                RT_STATUS => send(lines(&[ctl.status_report()])),
                RT_HOLD => ctl.feed_hold(),
                RT_RESUME => { ctl.resume(); shared.wake.notify_all(); }
                RT_RESET => {
                    ctl.soft_reset();
                    shared.wake.notify_all();
                    line.clear();
                    overflow = false;
                    send(BANNER.to_string());
                }
                // Jog cancel, the override bytes and the rest of the extended set: nothing on a
                // cutter to act on, and none is ever acknowledged.
                0x80..=0xff => {}
                b'\n' => {
                    let reply = if overflow {
                        vec![format!("error:{ERR_LINE_OVERFLOW}")]
                    } else {
                        ctl.line(&String::from_utf8_lossy(&line), Instant::now())
                    };
                    send(lines(&reply));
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
    quiet: Duration,
}

/// How often the runner looks at the quiet timeout and at a running cut.
const TICK: Duration = Duration::from_millis(50);

/// What the runner tells the operator when Ctrl-X stopped a cut and the cutter was never seen to
/// come to rest. The manager will not start another cut then, and reconnecting is the operator's
/// call — they can see the machine; the daemon cannot.
const UNCONFIRMED_STOP: &str = "Stopped, but the cutter was not seen to come to rest: moves already in its buffer may still run. Check the cutter, then Unlock ($X) to use it again";

/// How a program the runner took ended, short of failing.
#[derive(Debug, PartialEq)]
enum Outcome {
    Done,
    /// A soft reset stopped it. `at_rest` is the manager having seen the cutter stop (or nothing
    /// having been sent at all).
    Stopped { at_rest: bool },
}

impl Runner {
    fn new(config: &Config, factory: Arc<dyn DeviceBackendFactory>, shared: Arc<Shared>, profile: MachineProfile, caps: MachineCaps) -> Runner {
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
        Runner {
            shared,
            factory,
            manager: None,
            machine: config.machine.clone(),
            device: config.device.clone(),
            profile,
            caps,
            mapping,
            quiet: Duration::from_millis(config.quiet_timeout_ms),
        }
    }

    fn run(mut self) {
        loop {
            let program = {
                let mut ctl = self.shared.ctl.lock().unwrap();
                loop {
                    if let Some(p) = ctl.take_program(Instant::now()) { break p; }
                    ctl = self.shared.wake.wait_timeout(ctl, TICK).unwrap().0;
                }
            };
            let result = match self.cut(&program) {
                Ok(Outcome::Done | Outcome::Stopped { at_rest: true }) => Ok(()),
                Ok(Outcome::Stopped { at_rest: false }) => Err(UNCONFIRMED_STOP.to_string()),
                Err(e) => Err(e),
            };
            if let Err(reason) = &result {
                self.shared.message(reason);
            }
            self.shared.ctl.lock().unwrap().program_done(result);
        }
    }

    /// Whether a soft reset has come since `program` arrived.
    fn reset_since(&self, program: &Program) -> bool {
        self.shared.ctl.lock().unwrap().generation != program.generation
    }

    fn cut(&mut self, program: &Program) -> Result<Outcome, String> {
        let Some(prog) = build(&program.segments, &self.mapping, &self.machine, &self.profile) else {
            // ponytail: framing and dark programs move nothing. Neither driver can move the head
            // with the tool up on its own — a pass is polylines cut from their first point — so
            // a frame cannot be traced on the cutter. Add a bare-move pass to the Driver trait if
            // framing on the machine itself turns out to matter.
            self.shared.message("No cutting moves in this job, so nothing was sent to the cutter");
            return Ok(Outcome::Done);
        };
        let opts = PlanOptions { passes: prog.selections, expect_revision: None, allow_out_of_bounds: false };
        let plan = plan_cut(&prog.passes, &self.profile, &self.caps, &opts).map_err(|e| format!("Not cut: {e}"))?;
        let shared = self.shared.clone();
        let operator_confirms = self.caps.needs_operator_pass_confirm;
        // Ctrl-X between the program being taken and here (opening the cutter takes a while) is
        // not something the loop below can catch: it only cancels a job the manager has started.
        if self.reset_since(program) { return Ok(Outcome::Stopped { at_rest: true }); }
        let manager = self.connected()?;
        if self.reset_since(program) { return Ok(Outcome::Stopped { at_rest: true }); }
        if program.timed_out {
            self.shared.message(&format!(
                "This job did not end with M2, so it is cut as received after {:.1} s with no new lines. If the stream stalled, the rest of the job is not in it",
                self.quiet.as_secs_f64()
            ));
        }
        // `DeviceManager::cut` returns only once the first pass has been sent and the machine
        // has answered that it finished, which on a long pass is minutes. Called here, it would
        // leave nothing watching for Ctrl-X until then; on its own thread, this loop can cancel
        // through `cancel`, which is built to be called while `cut` is still inside the worker.
        let (tx, submitted_rx) = mpsc::channel();
        let (m, passes) = (manager.clone(), plan.cut_passes());
        thread::spawn(move || { let _ = tx.send(m.cut(passes)); });
        let stopped = || Ok(Outcome::Stopped { at_rest: manager.status().actions.cut });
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
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) if reset => return stopped(),
                    Ok(Err(e)) => return Err(format!("Not cut: {e}")),
                    Err(mpsc::TryRecvError::Disconnected) => return Err("Cut failed: the cutter stopped answering".into()),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            match st.phase {
                // A pass boundary is the one place a Silhouette can be held: its bytes are in the
                // machine's buffer once sent. Resumed here rather than waiting for an operator,
                // because each pass is a LightBurn layer on the same media, not a colour swap.
                // Never after a reset: the loop cancels instead.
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
                Phase::Idle if submitted => return if reset { stopped() } else { Ok(Outcome::Done) },
                Phase::Failed | Phase::Disconnected if submitted => {
                    if reset { return stopped(); }
                    let why = st.error.map(|e| e.to_string()).unwrap_or_else(|| "the cutter disconnected".into());
                    return Err(format!("Cut failed: {why}"));
                }
                _ => {}
            }
            thread::sleep(TICK);
        }
    }

    /// The device manager, connected to the configured cutter and ready for a job. A manager that
    /// cannot take one — after a failure, or after a stop that was never confirmed and that the
    /// operator has since unlocked with `$X` (the run loop holds the daemon in Alarm until then)
    /// — is re-opened, as the Cut Host's reconnect does.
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
