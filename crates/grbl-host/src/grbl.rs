// SPDX-License-Identifier: GPL-3.0-or-later
//! The GRBL 1.1 controller LightBurn believes it is talking to: the line protocol, the `$`
//! commands, the status report, and where one job ends and the next begins.
//!
//! No I/O and no cutter here. The server feeds it lines and real-time bytes and writes back what
//! it returns; the job runner takes finished programs from it. That split is what lets every
//! line be acknowledged at once while a cut runs for minutes: nothing in here waits on the
//! cutter. [doc: GRBL 1.1 interface, https://github.com/gnea/grbl/blob/master/doc/markdown/interface.md]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::gcode::{GcodeError, Interpreter, Segment};

pub const BANNER: &str = "\r\nGrbl 1.1h ['$' for help]\r\n";

/// GRBL's "invalid `$` statement" and "locked out during alarm".
const ERR_INVALID_STATEMENT: u8 = 3;
const ERR_ALARM_LOCK: u8 = 9;
/// Longer than GRBL's own 80 characters, since nothing here is short of memory; long enough that
/// only a stream gone wrong reaches it.
pub const MAX_LINE: usize = 256;
pub const ERR_LINE_OVERFLOW: u8 = 14;

/// What `$$`, `$I` and the status report state about the machine.
#[derive(Clone, Debug)]
pub struct Reported {
    pub s_max: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    /// `$110`/`$111`: the fastest feed the cutter's top speed corresponds to, mm/min.
    pub max_rate: f64,
}

/// A program the runner should cut, tagged with the reset generation it was received in.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub segments: Vec<Segment>,
    pub generation: u64,
    /// Ended by the quiet timeout rather than `M2`/`M30`, which the operator is told: a stream
    /// that stalled is cut as far as it got.
    pub timed_out: bool,
}

/// A client heard from this recently is still connected and polling; LightBurn sends `?` several
/// times a second.
const CLIENT_ALIVE: Duration = Duration::from_secs(2);

pub struct Controller {
    pub interp: Interpreter,
    reported: Reported,
    quiet: Duration,
    /// The program still being received.
    buffer: Vec<Segment>,
    last_line: Instant,
    /// The last byte of any kind from the client, `?` polls included.
    last_heard: Instant,
    /// Programs received in full, waiting for the cutter.
    ready: VecDeque<Program>,
    /// A program is with the cutter.
    pub cutting: bool,
    pub hold: bool,
    pub alarm: Option<String>,
    /// Bumped by every soft reset, so a running cut can tell it has been told to stop.
    pub generation: u64,
    /// Bumped by every new connection, so a replaced client's reader can tell its lines no
    /// longer belong to the program being received.
    pub session: u64,
}

impl Controller {
    pub fn new(reported: Reported, quiet: Duration) -> Controller {
        Controller {
            interp: Interpreter::default(),
            reported,
            quiet,
            buffer: Vec::new(),
            last_line: Instant::now(),
            last_heard: Instant::now(),
            ready: VecDeque::new(),
            cutting: false,
            hold: false,
            alarm: None,
            generation: 0,
            session: 0,
        }
    }

    pub fn busy(&self) -> bool { self.cutting || !self.buffer.is_empty() || !self.ready.is_empty() }

    /// `?`'s answer. The position is the last commanded point, since a Silhouette reports none.
    pub fn status_report(&self) -> String {
        let state = if self.alarm.is_some() {
            "Alarm"
        } else if self.hold && self.busy() {
            "Hold:0"
        } else if self.busy() {
            "Run"
        } else {
            "Idle"
        };
        let p = self.interp.position();
        let (f, s) = if self.busy() { (self.interp.feed(), self.interp.power()) } else { (0.0, 0.0) };
        format!("<{state}|MPos:{:.3},{:.3},0.000|FS:{:.0},{:.0}>", p.x, p.y, f, s)
    }

    /// `!`: GRBL holds only while moving.
    pub fn feed_hold(&mut self) {
        if self.busy() { self.hold = true; }
    }

    pub fn resume(&mut self) { self.hold = false; }

    /// Ctrl-X: drop everything received, stop the cutter (the runner sees the generation move),
    /// and start the parser over. An alarm survives, as in GRBL.
    pub fn soft_reset(&mut self) {
        self.generation += 1;
        self.buffer.clear();
        self.ready.clear();
        self.hold = false;
        self.interp.reset_modal();
    }

    /// A new client: GRBL prints its banner as if just reset, but a cut already running belongs
    /// to the cutter, not the connection, so it is left alone. A program still arriving from the
    /// client before is not: its tail is never coming. Returns the new session.
    pub fn on_connect(&mut self) -> u64 {
        self.session += 1;
        self.drop_unfinished();
        self.session
    }

    /// The client of `session` has gone. Only programs that ended are cut, so what it was still
    /// sending is dropped: the Cameo feeds the media out after a cut, and the rest of a split job
    /// would land on fresh media. A session already replaced has nothing left here to drop.
    pub fn on_disconnect(&mut self, session: u64) {
        if session == self.session {
            self.drop_unfinished();
        }
    }

    fn drop_unfinished(&mut self) {
        self.buffer.clear();
        self.interp.reset_modal();
        if !self.busy() { self.hold = false; }
    }

    /// The response lines for one received line, the last always `ok` or `error:N`.
    pub fn line(&mut self, line: &str, now: Instant) -> Vec<String> {
        let line = line.trim();
        self.last_line = now;
        self.last_heard = now;
        let mut out = Vec::new();
        let result = if line.starts_with('$') {
            self.system(line, &mut out)
        } else if line.is_empty() {
            Ok(())
        } else if self.alarm.is_some() {
            Err(ERR_ALARM_LOCK)
        } else {
            match self.interp.execute(line) {
                Ok(done) => {
                    self.buffer.extend(done.segments);
                    if done.program_end { self.finish_program(false); }
                    Ok(())
                }
                Err(e) => Err(e.code()),
            }
        };
        out.push(match result {
            Ok(()) => "ok".into(),
            Err(n) => format!("error:{n}"),
        });
        out
    }

    fn finish_program(&mut self, timed_out: bool) {
        if !self.buffer.is_empty() {
            let segments = std::mem::take(&mut self.buffer);
            self.ready.push_back(Program { segments, generation: self.generation, timed_out });
        }
    }

    /// The client sent something: a line or a real-time byte such as LightBurn's `?` poll.
    pub fn heard(&mut self, now: Instant) {
        self.last_heard = now;
    }

    /// The next program to cut, if the cutter is free to take one: a program ended by `M2`/`M30`,
    /// or — the fallback for a sender that never ends its programs — one that has gone quiet for
    /// the configured timeout. Marks the controller cutting.
    pub fn take_program(&mut self, now: Instant) -> Option<Program> {
        if self.cutting || self.hold || self.alarm.is_some() {
            return None;
        }
        // Only while the client is still polling: a client that went silent altogether (a laptop
        // asleep, Wi-Fi gone) has most likely not finished sending, and its half program is
        // dropped when its connection is closed rather than cut here.
        if self.ready.is_empty()
            && !self.buffer.is_empty()
            && now.duration_since(self.last_line) >= self.quiet
            && self.last_heard > self.last_line
            && now.duration_since(self.last_heard) < CLIENT_ALIVE
        {
            self.finish_program(true);
        }
        let program = self.ready.pop_front()?;
        self.cutting = true;
        Some(program)
    }

    /// The runner is done with a program; `Err` is the reason it was refused or failed, which
    /// puts the controller in Alarm and drops what was queued behind it. A hold ends with the
    /// program it held: left set, the next job would wait silently while status said Idle.
    pub fn program_done(&mut self, result: Result<(), String>) {
        self.cutting = false;
        self.hold = false;
        if let Err(reason) = result {
            self.alarm = Some(reason);
            self.buffer.clear();
            self.ready.clear();
        }
    }

    fn system(&mut self, line: &str, out: &mut Vec<String>) -> Result<(), u8> {
        let upper = line.to_ascii_uppercase();
        let r = &self.reported;
        match upper.as_str() {
            "$" => out.push("[HLP:$$ $# $G $I $N $x=val $Nx=line $J=line $SLP $C $X $H ~ ! ? ctrl-x]".into()),
            "$$" => {
                let settings: [(u32, String); 34] = [
                    (0, "10".into()), (1, "25".into()), (2, "0".into()), (3, "0".into()), (4, "0".into()),
                    (5, "0".into()), (6, "0".into()), (10, "1".into()), (11, "0.010".into()), (12, "0.002".into()),
                    (13, "0".into()), (20, "0".into()), (21, "0".into()), (22, "0".into()), (23, "0".into()),
                    (24, "25.000".into()), (25, "500.000".into()), (26, "250".into()), (27, "1.000".into()),
                    (30, format!("{:.0}", r.s_max)), (31, "0".into()), (32, "1".into()),
                    (100, "20.000".into()), (101, "20.000".into()), (102, "20.000".into()),
                    (110, format!("{:.3}", r.max_rate)), (111, format!("{:.3}", r.max_rate)), (112, "500.000".into()),
                    (120, "1000.000".into()), (121, "1000.000".into()), (122, "1000.000".into()),
                    (130, format!("{:.3}", r.width_mm)), (131, format!("{:.3}", r.height_mm)), (132, "0.000".into()),
                ];
                out.extend(settings.iter().map(|(n, v)| format!("${n}={v}")));
            }
            "$I" => {
                out.push("[VER:1.1h.20190825:cuthulhu-grbld]".into());
                out.push("[OPT:V,15,128]".into());
            }
            "$G" => out.push(self.interp.parser_state()),
            "$#" => {
                let o = self.interp.offset();
                for g in ["G54", "G55", "G56", "G57", "G58", "G59", "G28", "G30"] {
                    out.push(format!("[{g}:0.000,0.000,0.000]"));
                }
                out.push(format!("[G92:{:.3},{:.3},0.000]", o.x, o.y));
                out.push("[TLO:0.000]".into());
                out.push("[PRB:0.000,0.000,0.000:0]".into());
            }
            "$N" => out.extend(["$N0=".to_string(), "$N1=".to_string()]),
            "$X" => {
                if self.alarm.take().is_some() { out.push("[MSG:Caution: Unlocked]".into()); }
            }
            // ponytail: neither Silhouette driver has a home or a media-load command, so `$H`
            // only clears an alarm, as homing would. Wire it to the driver if one gains one.
            "$H" => { self.alarm = None; }
            "$SLP" => {}
            _ if upper.starts_with("$J=") => {
                if self.alarm.is_some() { return Err(ERR_ALARM_LOCK); }
                self.interp.jog(&line[3..]).map_err(GcodeError::code)?;
            }
            // Setting writes (`$30=…`, `$RST=…`): accepted so LightBurn's machine-settings dialog
            // does not fail, but ignored — the daemon's own config is what it runs on.
            _ if upper.starts_with("$RST=") || is_setting_write(&upper) => {}
            _ => return Err(ERR_INVALID_STATEMENT),
        }
        Ok(())
    }
}

fn is_setting_write(s: &str) -> bool {
    let Some((key, _)) = s[1..].split_once('=') else { return false };
    !key.is_empty() && (key.bytes().all(|b| b.is_ascii_digit()) || key == "N0" || key == "N1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctl() -> Controller {
        Controller::new(Reported { s_max: 1000.0, width_mm: 295.0, height_mm: 2999.0, max_rate: 6000.0 }, Duration::from_millis(100))
    }

    #[test]
    fn every_line_gets_one_ok_or_error_last() {
        let mut c = ctl();
        let t = Instant::now();
        assert_eq!(c.line("G21", t), vec!["ok"]);
        assert_eq!(c.line("", t), vec!["ok"]);
        assert_eq!(c.line("G38.2 X1", t), vec!["error:20"]);
        assert_eq!(c.line("$bogus", t), vec!["error:3"]);
        let i = c.line("$I", t);
        assert_eq!(i, vec!["[VER:1.1h.20190825:cuthulhu-grbld]", "[OPT:V,15,128]", "ok"]);
        let s = c.line("$$", t);
        assert!(s.contains(&"$30=1000".to_string()) && s.contains(&"$32=1".to_string()));
        assert!(s.contains(&"$130=295.000".to_string()) && s.contains(&"$131=2999.000".to_string()));
        assert_eq!(c.line("$30=255", t), vec!["ok"]);
        assert_eq!(c.line("$J=G91 X10 F1000", t), vec!["ok"]);
        assert_eq!(c.status_report(), "<Idle|MPos:10.000,0.000,0.000|FS:0,0>", "a jog is not a job");
    }

    #[test]
    fn a_program_is_ready_on_m2_or_after_the_quiet_timeout() {
        let mut c = ctl();
        let t = Instant::now();
        c.line("M3 S500 G1 X10 F600", t);
        assert!(c.status_report().starts_with("<Run|"));
        assert_eq!(c.take_program(t), None, "still arriving");
        c.heard(t + Duration::from_millis(150));
        let p = c.take_program(t + Duration::from_millis(150)).expect("went quiet, still polling");
        assert!(p.timed_out, "the runner says it was cut on the fallback");
        assert_eq!(c.take_program(t + Duration::from_secs(9)), None, "the cutter is busy");
        c.program_done(Ok(()));
        assert!(c.status_report().starts_with("<Idle|"));

        c.line("G1 X20", t);
        c.line("M2", t);
        let p = c.take_program(t).expect("M2 ends it without waiting");
        assert_eq!(p.segments.len(), 1);
        assert!(!p.timed_out);
    }

    #[test]
    fn a_client_gone_mid_program_leaves_nothing_to_cut() {
        let mut c = ctl();
        let t = Instant::now();
        let first = c.on_connect();
        c.line("M3 S500 G1 X10 F600", t);
        c.on_disconnect(first);
        assert_eq!(c.take_program(t + Duration::from_secs(60)), None, "the half program was dropped");
        assert!(c.status_report().starts_with("<Idle|"));

        // A replacing connection drops the old client's half program too, and the old reader's
        // late disconnect does not touch the new one's.
        let old = c.on_connect();
        c.line("M3 S500 G1 X10 F600", t);
        let new = c.on_connect();
        c.on_disconnect(old);
        c.line("M3 S500 G1 X20 F600", t);
        c.line("M2", t);
        let p = c.take_program(t).unwrap();
        assert_eq!(p.segments.len(), 1, "only the new client's program");
        c.on_disconnect(new);
    }

    #[test]
    fn a_client_silent_altogether_is_not_cut_on_the_quiet_timeout() {
        let mut c = ctl();
        let t = Instant::now();
        c.line("M3 S500 G1 X10 F600", t);
        assert_eq!(c.take_program(t + Duration::from_millis(500)), None, "no polls since its last line: just gone");
        c.heard(t + Duration::from_secs(5));
        assert!(c.take_program(t + Duration::from_secs(5)).is_some(), "polling but sending nothing: cut");
    }

    #[test]
    fn an_ended_program_survives_its_client() {
        let mut c = ctl();
        let t = Instant::now();
        let s = c.on_connect();
        c.line("M3 S500 G1 X10 F600", t);
        c.line("M2", t);
        c.on_disconnect(s);
        assert!(c.take_program(t).is_some());
    }

    #[test]
    fn a_hold_ends_with_the_program_it_held() {
        let mut c = ctl();
        let t = Instant::now();
        c.line("M3 S500 G1 X10 F600", t);
        c.line("M2", t);
        c.take_program(t).unwrap();
        c.feed_hold();
        assert!(c.status_report().starts_with("<Hold:0|"));
        c.program_done(Ok(()));
        assert!(c.status_report().starts_with("<Idle|"));
        c.line("G1 X20", t);
        c.line("M2", t);
        assert!(c.take_program(t).is_some(), "the next job is not held by the last one's pause");
    }

    #[test]
    fn hold_keeps_a_program_back_and_reset_drops_it() {
        let mut c = ctl();
        let t = Instant::now();
        c.line("G0 X1", t);
        c.line("M2", t);
        c.feed_hold();
        assert!(c.status_report().starts_with("<Hold:0|"));
        assert_eq!(c.take_program(t), None);
        c.resume();
        c.soft_reset();
        assert_eq!(c.take_program(t), None, "reset dropped it");
        assert!(c.status_report().starts_with("<Idle|"));
    }

    #[test]
    fn a_refused_program_alarms_until_unlocked() {
        let mut c = ctl();
        let t = Instant::now();
        c.line("G1 X1", t);
        c.line("M2", t);
        c.take_program(t).unwrap();
        c.program_done(Err("off the bed".into()));
        assert!(c.status_report().starts_with("<Alarm|"));
        assert_eq!(c.line("G1 X2", t), vec!["error:9"]);
        assert_eq!(c.line("$X", t), vec!["[MSG:Caution: Unlocked]", "ok"]);
        assert_eq!(c.line("G1 X2", t), vec!["ok"]);
    }
}
