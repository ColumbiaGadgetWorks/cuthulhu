// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon end to end over TCP: a LightBurn-shaped program streamed the way LightBurn
//! streams (character counting against GRBL's 128-byte buffer, `?` interleaved), cut through the
//! real Cameo 1 driver and `DeviceManager`, with only the Transport replaced.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use driver_core::{DeviceBackendFactory, DeviceInfo, Driver, Transport, TransportError, TransportKind};
use grbl_host::config::Config;
use grbl_host::dryrun::FileFactory;
use grbl_host::server::Daemon;

const FIXTURE: &str = include_str!("fixtures/square-and-circle.gc");
const RX_BUFFER: usize = 128;

fn test_config() -> Config {
    // Shorter than `Config::parse` allows, which is the point: the tests built from this one
    // would otherwise wait out the production timeouts.
    Config { listen: "127.0.0.1:0".into(), quiet_timeout_ms: 300, ..Config::default() }
}

fn start(factory: Arc<dyn DeviceBackendFactory>) -> SocketAddr {
    start_with(test_config(), factory)
}

fn start_with(config: Config, factory: Arc<dyn DeviceBackendFactory>) -> SocketAddr {
    let daemon = Daemon::bind(&config, factory).unwrap();
    let addr = daemon.local_addr();
    thread::spawn(move || daemon.serve());
    addr
}

struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    /// Every line the daemon sent, in order.
    log: Vec<String>,
}

impl Client {
    fn connect(addr: SocketAddr) -> Client {
        let stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        let mut c = Client { stream, reader, log: Vec::new() };
        c.expect_banner();
        c
    }

    fn read_line(&mut self) -> String {
        let mut s = String::new();
        let n = self.reader.read_line(&mut s).expect("the daemon answers within 10 s");
        assert!(n > 0, "the daemon closed the connection; so far: {:?}", self.log);
        let s = s.trim_end().to_string();
        self.log.push(s.clone());
        s
    }

    fn expect_banner(&mut self) {
        loop {
            if self.read_line().starts_with("Grbl 1.1h") { return; }
        }
    }

    /// LightBurn's character counting: never more than 128 bytes unacknowledged, a `?` every few
    /// lines. Returns each line's `ok`/`error:N` in order.
    fn stream(&mut self, program: &str) -> Vec<String> {
        let mut in_flight: VecDeque<usize> = VecDeque::new();
        let mut acks = Vec::new();
        for (n, line) in program.lines().enumerate() {
            let len = line.len() + 1;
            while in_flight.iter().sum::<usize>() + len > RX_BUFFER {
                self.read_ack(&mut in_flight, &mut acks);
            }
            self.stream.write_all(format!("{line}\n").as_bytes()).unwrap();
            in_flight.push_back(len);
            if n % 4 == 0 { self.stream.write_all(b"?").unwrap(); }
        }
        while !in_flight.is_empty() { self.read_ack(&mut in_flight, &mut acks); }
        acks
    }

    fn read_ack(&mut self, in_flight: &mut VecDeque<usize>, acks: &mut Vec<String>) {
        let l = self.read_line();
        if l == "ok" || l.starts_with("error:") {
            in_flight.pop_front().expect("no more acks than lines");
            acks.push(l);
        }
    }

    fn send(&mut self, line: &str) -> Vec<String> {
        self.stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        let mut out = Vec::new();
        loop {
            let l = self.read_line();
            // A status report still owed for a `?` sent earlier is not this line's answer.
            if l.starts_with('<') { continue; }
            let done = l == "ok" || l.starts_with("error:");
            out.push(l);
            if done { return out; }
        }
    }

    fn status(&mut self) -> String {
        self.stream.write_all(b"?").unwrap();
        loop {
            let l = self.read_line();
            if l.starts_with('<') { return l; }
        }
    }

    fn wait_for(&mut self, state: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let s = self.status();
            if s.starts_with(&format!("<{state}|")) { return s; }
            assert!(Instant::now() < deadline, "never reached {state}; last {s}; log {:?}", self.log);
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// GPGL commands, split on the ETX terminator, without the ESC ENQ status polls the
/// `DeviceManager` sends between passes (they carry no terminator of their own).
fn commands(bytes: &[u8]) -> Vec<String> {
    const STATUS_POLL: &str = "\u{1b}\u{05}";
    const ETX: char = '\u{03}';
    String::from_utf8_lossy(bytes).replace(STATUS_POLL, "").split(ETX).map(str::to_string).collect()
}

#[test]
fn a_lightburn_program_is_acked_in_order_and_cut_as_two_passes() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let addr = start(Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut c = Client::connect(addr);

    assert_eq!(c.send("$I"), vec!["[VER:1.1h.20190825:cuthulhu-grbld]", "[OPT:V,15,128]", "ok"]);
    let settings = c.send("$$");
    assert!(settings.contains(&"$30=1000".to_string()));
    assert!(settings.contains(&"$130=295.000".to_string()), "{settings:?}");

    let acks = c.stream(FIXTURE);
    assert_eq!(acks.len(), FIXTURE.lines().count(), "one ack per line");
    assert!(acks.iter().all(|a| a == "ok"), "{acks:?}");
    assert!(c.log.iter().any(|l| l.starts_with("<Run|")), "busy while the program was arriving: {:?}", c.log);

    let idle = c.wait_for("Idle");
    assert_eq!(idle, "<Idle|MPos:0.000,0.000,0.000|FS:0,0>", "position is the last commanded point");

    let cmds = commands(&std::fs::read(&out).unwrap());
    let at = |c: &str| cmds.iter().position(|x| x == c).unwrap_or_else(|| panic!("no {c} in {cmds:?}"));
    // Square: F3000 â†’ speed 5, S800 â†’ force 26. Circle: F1200 â†’ 2, S300 â†’ 10. In that order.
    assert!(at("!5") < at("FX26") && at("FX26") < at("!2") && at("!2") < at("FX10"), "{cmds:?}");
    // The Cameo 1 takes (y, x) in 1/20 mm, offset by its 9 mm left and 1 mm top margins.
    let square_start = at("M220,380");
    assert_eq!(&cmds[square_start + 1..square_start + 5], ["D220,1380", "D1220,1380", "D1220,380", "D220,380"]);
    let circle: Vec<_> = cmds[at("FX10")..].iter().filter(|c| c.starts_with('D')).collect();
    assert!(circle.len() > 40, "the circle was linearised: {}", circle.len());
    assert_eq!(cmds.iter().filter(|c| c.starts_with('M')).count(), 3, "two cuts and the feed-out: {cmds:?}");
    assert_eq!(cmds.iter().filter(|c| *c == "SO0").count(), 1, "one session for both passes");
}

#[test]
fn a_program_off_the_bed_alarms_and_cuts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let addr = start(Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut c = Client::connect(addr);

    let acks = c.stream("G21 G90\nM3 S500\nG1 X400 Y10 F600\nM5\nM2");
    assert!(acks.iter().all(|a| a == "ok"));
    c.wait_for("Alarm");
    assert!(c.log.iter().any(|l| l.starts_with("[MSG:Not cut:")), "the reason reaches the console: {:?}", c.log);
    assert_eq!(c.send("G0 X1"), vec!["error:9"], "locked until unlocked");
    assert_eq!(c.send("$X"), vec!["[MSG:Caution: Unlocked]", "ok"]);
    c.wait_for("Idle");
    assert!(std::fs::read(&out).unwrap().is_empty(), "nothing was sent to the cutter");
}

#[test]
fn framing_is_acked_but_never_cuts() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let addr = start(Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut c = Client::connect(addr);
    // LightBurn's frame on a GRBL laser: the outline at a power too low to mark.
    c.stream("G90\nM4 S10\nG1 X10 Y10 F6000\nX60\nY60\nX10\nY10\nM5\nG0 X0 Y0");
    c.wait_for("Idle");
    assert!(c.log.iter().any(|l| l.contains("No cutting moves")), "{:?}", c.log);
    assert!(std::fs::read(&out).unwrap().is_empty());
}

#[test]
fn a_second_client_is_told_and_closed() {
    let dir = tempfile::tempdir().unwrap();
    let addr = start(Arc::new(FileFactory::new("cameo1", &dir.path().join("cut.bin")).unwrap()));
    let _first = Client::connect(addr);
    let second = TcpStream::connect(addr).unwrap();
    second.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut lines = BufReader::new(second).lines();
    assert!(lines.next().unwrap().unwrap().contains("already has a LightBurn connected"));
    assert!(lines.next().is_none(), "then closed");
}

/// A cutter that reports itself busy until `done` is set, so a test can catch a cut in flight.
struct SlowCutter {
    written: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

impl DeviceBackendFactory for SlowCutter {
    fn list_devices(&self) -> Vec<DeviceInfo> {
        vec![DeviceInfo {
            instance_id: "test".into(),
            machine_id: "cameo1".into(),
            transport: TransportKind::Usb { locator: "test".into() },
            candidate: false,
            host: None,
        }]
    }
    fn driver_for(&self, machine_id: &str) -> Option<Box<dyn Driver + Send>> {
        driver_registry::HardwareBackendFactory.driver_for(machine_id)
    }
    fn open_transport(&self, _: &DeviceInfo) -> Result<Box<dyn Transport>, TransportError> {
        Ok(Box::new(SlowTransport { written: self.written.clone(), done: self.done.clone() }))
    }
}

struct SlowTransport {
    written: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

impl Transport for SlowTransport {
    fn write(&mut self, b: &[u8]) -> Result<usize, TransportError> {
        self.written.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn read(&mut self, buf: &mut [u8], _: Duration) -> Result<usize, TransportError> {
        buf[0] = if self.done.load(Ordering::SeqCst) { b'0' } else { b'1' };
        buf[1] = 0x03;
        Ok(2)
    }
}

#[test]
fn soft_reset_stops_a_running_cut_and_drops_what_was_buffered() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    let addr = start(Arc::new(SlowCutter { written: written.clone(), done: done.clone() }));
    let mut c = Client::connect(addr);

    c.stream("G90\nM3 S800\nG1 X10 Y10 F3000\nX20\nM5\nM2");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !written.lock().unwrap().windows(8).any(|w| w == b"D220,380") {
        assert!(Instant::now() < deadline, "the cut never started");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(c.status().starts_with("<Run|"), "the cutter is still busy");

    // A second program arriving while the first cuts, then Ctrl-X before it ends.
    c.stream("M3 S800\nG1 X50 F3000");
    c.stream.write_all(&[0x18]).unwrap();
    c.expect_banner();
    // This cutter never reports itself at rest, so the stop is unconfirmed: the daemon stays in
    // Alarm rather than reopening the cutter on its own.
    c.wait_for("Alarm");
    assert!(c.log.iter().any(|l| l.contains("not seen to come to rest")), "{:?}", c.log);
    let before = written.lock().unwrap().len();
    thread::sleep(Duration::from_millis(600)); // past the quiet timeout
    assert_eq!(written.lock().unwrap().len(), before, "the buffered program was dropped, not cut");
    assert!(!commands(&written.lock().unwrap()).contains(&"SO0".to_string()), "the session never closed normally");
    assert_eq!(c.send("G0 X1"), vec!["error:9"], "locked until the operator unlocks");

    // Unlocked, the cutter is usable again: the next program reopens it and cuts.
    done.store(true, Ordering::SeqCst);
    assert_eq!(c.send("$X"), vec!["[MSG:Caution: Unlocked]", "ok"]);
    c.stream("M3 S800\nG1 X30 Y10 F3000\nM2");
    c.wait_for("Idle");
    assert!(commands(&written.lock().unwrap()).contains(&"SO0".to_string()), "{:?}", c.log);
}

fn slow_cutter() -> (Arc<SlowCutter>, Arc<Mutex<Vec<u8>>>, Arc<AtomicBool>) {
    let written = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    (Arc::new(SlowCutter { written: written.clone(), done: done.clone() }), written, done)
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "{what} never happened");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_pause_holds_the_next_layer_until_resumed() {
    let (cutter, written, done) = slow_cutter();
    let addr = start(cutter);
    let mut c = Client::connect(addr);
    let has = |cmd: &str| commands(&written.lock().unwrap()).iter().any(|x| x == cmd);

    // Two layers: force 26 at speed 5, then force 10 at speed 2.
    c.stream("G90\nM3 S800\nG1 X10 Y10 F3000\nX20\nS300 F1200 X30\nM5\nM2");
    wait_until("the first layer is sent", || has("FX26"));
    c.stream.write_all(b"!").unwrap();
    assert!(c.status().starts_with("<Hold:0|"));

    done.store(true, Ordering::SeqCst); // the first layer finishes
    thread::sleep(Duration::from_millis(800));
    assert!(!has("FX10"), "the second layer waits for resume");
    assert!(c.status().starts_with("<Hold:0|"), "status says held, not idle");

    c.stream.write_all(b"~").unwrap();
    c.wait_for("Idle");
    assert!(has("FX10") && has("SO0"), "resumed and finished");

    // The pause ended with the job: the next one runs without a resume.
    let before = written.lock().unwrap().len();
    c.stream("M3 S800\nG1 X40 F3000\nM2");
    c.wait_for("Idle");
    assert!(written.lock().unwrap().len() > before);
}

#[test]
fn a_job_without_m2_is_cut_on_the_quiet_timeout_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let addr = start(Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut c = Client::connect(addr);
    c.stream("G90\nM3 S800\nG1 X10 Y10 F3000\nX20\nM5");
    // Still polling, as LightBurn does: the fallback only fires for a client that is there.
    wait_until("the fallback cut", || { c.status(); !std::fs::read(&out).unwrap().is_empty() });
    c.wait_for("Idle");
    assert!(c.log.iter().any(|l| l.starts_with("[MSG:") && l.contains("did not end with M2")), "{:?}", c.log);
}

#[test]
fn a_client_gone_mid_job_gets_nothing_cut() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let addr = start(Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut c = Client::connect(addr);
    c.stream("G90\nM3 S800\nG1 X10 Y10 F3000\nX20");
    c.stream.shutdown(std::net::Shutdown::Both).unwrap();
    drop(c);
    thread::sleep(Duration::from_millis(800)); // well past the quiet timeout
    let mut c = Client::connect(addr);
    c.wait_for("Idle");
    assert!(std::fs::read(&out).unwrap().is_empty(), "half a job is never cut");
}

#[test]
fn a_silent_client_is_replaced_by_a_new_connection_and_its_half_job_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("cut.bin");
    let config = Config { stale_client_ms: 500, ..test_config() };
    let addr = start_with(config, Arc::new(FileFactory::new("cameo1", &out).unwrap()));
    let mut first = Client::connect(addr);
    first.stream("G90\nM3 S800\nG1 X10 Y10 F3000\nX20");
    thread::sleep(Duration::from_millis(700)); // silent: a laptop asleep

    let mut second = Client::connect(addr);
    let mut rest = String::new();
    let n = first.reader.read_line(&mut rest).expect("the old connection is closed, not left hanging");
    assert_eq!(n, 0, "closed: {rest:?}");
    second.wait_for("Idle");
    thread::sleep(Duration::from_millis(500));
    assert!(std::fs::read(&out).unwrap().is_empty(), "the replaced client's half job was dropped");

    // And the new one is a working client.
    assert!(second.stream("M3 S800\nG1 X10 Y10 F3000\nX20\nM2").iter().all(|a| a == "ok"));
    second.wait_for("Idle");
    assert!(!std::fs::read(&out).unwrap().is_empty());
}

#[test]
fn a_client_silent_past_the_timeout_is_disconnected() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config { client_timeout_ms: 500, ..test_config() };
    let addr = start_with(config, Arc::new(FileFactory::new("cameo1", &dir.path().join("cut.bin")).unwrap()));
    let mut c = Client::connect(addr);
    let started = Instant::now();
    let mut rest = String::new();
    assert_eq!(c.reader.read_line(&mut rest).unwrap(), 0, "closed by the daemon: {rest:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    // The slot is free again: a new client is accepted at once.
    Client::connect(addr).wait_for("Idle");
}

#[test]
fn a_client_outside_the_allow_list_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config { allow: vec!["192.0.2.0/24".into()], ..test_config() };
    let addr = start_with(config, Arc::new(FileFactory::new("cameo1", &dir.path().join("cut.bin")).unwrap()));
    let refused = TcpStream::connect(addr).unwrap();
    refused.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut lines = BufReader::new(refused).lines();
    assert!(lines.next().unwrap().unwrap().contains("does not accept connections from this address"));
    assert!(lines.next().is_none(), "then closed");

    let config = Config { allow: vec!["127.0.0.1".into()], ..test_config() };
    let addr = start_with(config, Arc::new(FileFactory::new("cameo1", &dir.path().join("cut2.bin")).unwrap()));
    Client::connect(addr).wait_for("Idle");
}
