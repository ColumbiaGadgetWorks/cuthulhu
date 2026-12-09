// SPDX-License-Identifier: GPL-3.0-or-later
//! The G-code a GRBL laser controller accepts, read into straight moves.
//!
//! Only what LightBurn sends a GRBL device in Line mode is understood; anything else is refused
//! with the error GRBL itself would give, so LightBurn's console names the line rather than the
//! cutter quietly doing something else. Nothing here knows about blades: a move is a move, with
//! the spindle's power and feed attached when the laser would have been on. Whether that power
//! cuts is `job`'s decision, because the threshold is configuration.

use geometry::Point;

/// GRBL 1.1's error numbers, as LightBurn's console prints them.
/// [doc: GRBL 1.1 error codes, https://github.com/gnea/grbl/blob/master/doc/csv/error_codes_en_US.csv]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcodeError {
    ExpectedCommandLetter,
    BadNumberFormat,
    UnsupportedCommand,
    ModalGroupViolation,
    NoAxisWords,
    InvalidTarget,
}

impl GcodeError {
    pub fn code(self) -> u8 {
        match self {
            GcodeError::ExpectedCommandLetter => 1,
            GcodeError::BadNumberFormat => 2,
            GcodeError::UnsupportedCommand => 20,
            GcodeError::ModalGroupViolation => 21,
            GcodeError::NoAxisWords => 26,
            GcodeError::InvalidTarget => 33,
        }
    }
}

/// What the laser would have been doing on a move: on, at this power (`S`) and feed (mm/min).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Laser {
    pub power: f64,
    pub feed: f64,
}

/// One straight move, in machine millimetres as the G-code means them (before any Y mapping).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub from: Point,
    pub to: Point,
    /// `None` for a rapid, or any move with the spindle off.
    pub laser: Option<Laser>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Executed {
    pub segments: Vec<Segment>,
    /// `M2` or `M30`: the program said it is finished.
    pub program_end: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion { Rapid, Linear, Cw, Ccw, None }

/// How far a linearised arc may stray from the true curve, in mm. Still well inside what a drag
/// blade holds (its offset alone is ~0.25 mm), and coarse enough that a slow pass is not
/// kilobytes of tiny chords: the machine buffers what it is sent, and the driver's wait for a
/// pass to finish starts only once the last of it is accepted.
const ARC_TOLERANCE_MM: f64 = 0.05;

/// GRBL's modal state for the words LightBurn uses.
#[derive(Clone, Debug)]
pub struct Interpreter {
    /// The last commanded point, machine coordinates. The Silhouette reports no position, so this
    /// is also what a status report shows.
    pos: Point,
    /// `G92`'s offset: machine = work + offset.
    offset: Point,
    absolute: bool,
    inches: bool,
    motion: Motion,
    /// mm/min, already converted from inches.
    feed: f64,
    power: f64,
    spindle_on: bool,
}

impl Default for Interpreter {
    fn default() -> Self {
        Interpreter {
            pos: Point { x: 0.0, y: 0.0 },
            offset: Point { x: 0.0, y: 0.0 },
            absolute: true,
            inches: false,
            motion: Motion::Rapid,
            feed: 0.0,
            power: 0.0,
            spindle_on: false,
        }
    }
}

/// A line split into its words, comments removed. `( )` comments end at the parenthesis, `;`
/// at the end of the line, as in GRBL.
pub fn words(line: &str) -> Result<Vec<(char, f64)>, GcodeError> {
    let mut clean = String::with_capacity(line.len());
    let mut in_paren = false;
    for c in line.chars() {
        match c {
            '(' => in_paren = true,
            ')' => in_paren = false,
            ';' if !in_paren => break,
            _ if in_paren || c.is_whitespace() => {}
            _ => clean.push(c.to_ascii_uppercase()),
        }
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let letter = bytes[i] as char;
        if !letter.is_ascii_alphabetic() {
            return Err(GcodeError::ExpectedCommandLetter);
        }
        i += 1;
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'.' | b'-' | b'+')) {
            i += 1;
        }
        let value: f64 = clean[start..i].parse().map_err(|_| GcodeError::BadNumberFormat)?;
        if !value.is_finite() {
            return Err(GcodeError::BadNumberFormat);
        }
        out.push((letter, value));
    }
    Ok(out)
}

/// A G or M number times ten, so `G92.1` and `G92` are told apart without comparing floats.
fn code(v: f64) -> i32 { (v * 10.0).round() as i32 }

impl Interpreter {
    pub fn position(&self) -> Point { self.pos }
    pub fn offset(&self) -> Point { self.offset }
    pub fn feed(&self) -> f64 { self.feed }
    pub fn power(&self) -> f64 { self.power }

    /// What GRBL resets on a soft reset or a new connection: the modal state, not the position
    /// or the `G92` offset (GRBL keeps both).
    pub fn reset_modal(&mut self) {
        *self = Interpreter { pos: self.pos, offset: self.offset, ..Interpreter::default() };
    }

    /// `$G`'s answer.
    pub fn parser_state(&self) -> String {
        let motion = match self.motion { Motion::Rapid => "G0", Motion::Linear => "G1", Motion::Cw => "G2", Motion::Ccw => "G3", Motion::None => "G80" };
        let units = if self.inches { "G20" } else { "G21" };
        let dist = if self.absolute { "G90" } else { "G91" };
        let spindle = if self.spindle_on { "M3" } else { "M5" };
        format!("[GC:{motion} G54 G17 {units} {dist} G94 {spindle} M9 T0 F{} S{}]", self.feed.round(), self.power.round())
    }

    /// `$J=` — a jog is a blade-up move and changes no modal state, as GRBL's jog does not.
    pub fn jog(&mut self, line: &str) -> Result<Point, GcodeError> {
        let mut scratch = self.clone();
        scratch.spindle_on = false;
        scratch.motion = Motion::Linear;
        let done = scratch.execute(line)?;
        if done.program_end || done.segments.iter().any(|s| s.laser.is_some()) {
            return Err(GcodeError::UnsupportedCommand);
        }
        self.pos = scratch.pos;
        Ok(self.pos)
    }

    pub fn execute(&mut self, line: &str) -> Result<Executed, GcodeError> {
        let words = words(line)?;
        let mut motion: Option<Motion> = None;
        let mut machine_coords = false;
        let mut set_offset = false;
        let mut clear_offset = false;
        let mut program_end = false;
        let mut spindle: Option<bool> = None;
        let (mut x, mut y, mut i, mut j) = (None, None, None, None);
        let mut feed = None;
        let mut power = None;
        let mut units = None;
        let mut distance = None;
        // Modal groups seen on this line; two words from one group is GRBL's error 21.
        let mut groups: u32 = 0;
        let mut group = |g: u32| -> Result<(), GcodeError> {
            if groups & (1 << g) != 0 { return Err(GcodeError::ModalGroupViolation); }
            groups |= 1 << g;
            Ok(())
        };

        for &(letter, value) in &words {
            match letter {
                'G' => match code(value) {
                    0 => { group(1)?; motion = Some(Motion::Rapid) }
                    10 => { group(1)?; motion = Some(Motion::Linear) }
                    20 => { group(1)?; motion = Some(Motion::Cw) }
                    30 => { group(1)?; motion = Some(Motion::Ccw) }
                    800 => { group(1)?; motion = Some(Motion::None) }
                    // Dwell: a cutter has nothing to wait for.
                    40 => group(0)?,
                    920 => { group(0)?; set_offset = true }
                    921 => { group(0)?; clear_offset = true }
                    530 => { group(0)?; machine_coords = true }
                    200 => { group(6)?; units = Some(true) }
                    210 => { group(6)?; units = Some(false) }
                    900 => { group(3)?; distance = Some(true) }
                    910 => { group(3)?; distance = Some(false) }
                    // Accepted because they restate GRBL's only supported value: XY plane,
                    // incremental arc centres, units/min feed, G54, no cutter/length offsets.
                    170 => group(2)?,
                    911 => group(4)?,
                    940 => group(5)?,
                    540 => group(12)?,
                    400 | 490 => {}
                    _ => return Err(GcodeError::UnsupportedCommand),
                },
                'M' => match code(value) {
                    20 | 300 => { group(8)?; program_end = true }
                    30 | 40 => { group(7)?; spindle = Some(true) }
                    50 => { group(7)?; spindle = Some(false) }
                    // Pause, optional stop and coolant: nothing on a cutter answers to them.
                    0 | 10 | 70 | 80 | 90 => {}
                    _ => return Err(GcodeError::UnsupportedCommand),
                },
                'X' => x = Some(value),
                'Y' => y = Some(value),
                'I' => i = Some(value),
                'J' => j = Some(value),
                'F' => feed = Some(value),
                'S' => power = Some(value),
                // Z has no meaning on a drag cutter; line numbers, tool numbers and dwell times
                // carry nothing to act on.
                'Z' | 'K' | 'N' | 'T' | 'P' => {}
                _ => return Err(GcodeError::UnsupportedCommand),
            }
        }

        // GRBL's order of execution: feed, spindle, units, distance mode, offsets, motion.
        if let Some(u) = units { self.inches = u; }
        let scale = if self.inches { 25.4 } else { 1.0 };
        if let Some(f) = feed { self.feed = f * scale; }
        if let Some(s) = power { self.power = s.max(0.0); }
        if let Some(on) = spindle { self.spindle_on = on; }
        if let Some(a) = distance { self.absolute = a; }
        if clear_offset { self.offset = Point { x: 0.0, y: 0.0 }; }

        let has_axes = x.is_some() || y.is_some();
        let resolve = |current: f64, given: Option<f64>, offset: f64, absolute: bool| match given {
            None => current,
            Some(v) if machine_coords => v * scale,
            Some(v) if absolute => v * scale + offset,
            Some(v) => current + v * scale,
        };
        let mut done = Executed { segments: Vec::new(), program_end };

        if set_offset {
            // G92 X.. Y..: the current point becomes the given work coordinate.
            if let Some(v) = x { self.offset.x = self.pos.x - v * scale; }
            if let Some(v) = y { self.offset.y = self.pos.y - v * scale; }
        } else {
            if let Some(m) = motion { self.motion = m; }
            if has_axes || (i.is_some() || j.is_some()) {
                let target = Point {
                    x: resolve(self.pos.x, x, self.offset.x, self.absolute),
                    y: resolve(self.pos.y, y, self.offset.y, self.absolute),
                };
                let laser = (self.spindle_on && self.power > 0.0)
                    .then_some(Laser { power: self.power, feed: self.feed });
                match self.motion {
                    Motion::Rapid => done.segments.push(Segment { from: self.pos, to: target, laser: None }),
                    Motion::Linear => done.segments.push(Segment { from: self.pos, to: target, laser }),
                    Motion::Cw | Motion::Ccw => {
                        if i.is_none() && j.is_none() { return Err(GcodeError::InvalidTarget); }
                        let centre = Point { x: self.pos.x + i.unwrap_or(0.0) * scale, y: self.pos.y + j.unwrap_or(0.0) * scale };
                        let points = arc(self.pos, target, centre, self.motion == Motion::Cw)?;
                        let mut from = self.pos;
                        for p in points {
                            done.segments.push(Segment { from, to: p, laser });
                            from = p;
                        }
                    }
                    Motion::None => return Err(GcodeError::NoAxisWords),
                }
                self.pos = target;
            } else if matches!(motion, Some(Motion::Cw | Motion::Ccw)) {
                return Err(GcodeError::NoAxisWords);
            }
        }

        if program_end {
            // M2/M30 restore GRBL's program defaults; the position and G92 stay, as in GRBL.
            self.reset_modal();
            self.motion = Motion::Linear;
        }
        Ok(done)
    }
}

/// The points along an arc from `start` to `end` about `centre`, `end` last. Clockwise in the
/// G-code's own frame (Y up); the Y mapping happens after, on the points, so it cannot bend the
/// direction. A start equal to the end is a full circle, as in GRBL.
fn arc(start: Point, end: Point, centre: Point, clockwise: bool) -> Result<Vec<Point>, GcodeError> {
    use std::f64::consts::TAU;
    let r = ((start.x - centre.x).powi(2) + (start.y - centre.y).powi(2)).sqrt();
    let r_end = ((end.x - centre.x).powi(2) + (end.y - centre.y).powi(2)).sqrt();
    // GRBL's own tolerance for an end point off the circle: over 0.005 mm and over either
    // 0.5 mm or 0.1 % of the radius is error 33.
    // [src: grbl grbl/gcode.c, the IJK arc branch's "Arc definition error" check (GPL-3.0+)]
    let delta = (r - r_end).abs();
    if r <= 0.0 || (delta > 0.005 && (delta > 0.5 || delta > 0.001 * r)) {
        return Err(GcodeError::InvalidTarget);
    }
    let a0 = (start.y - centre.y).atan2(start.x - centre.x);
    let a1 = (end.y - centre.y).atan2(end.x - centre.x);
    let mut sweep = a1 - a0;
    const EPS: f64 = 1e-9;
    if clockwise {
        if sweep >= -EPS { sweep -= TAU; }
    } else if sweep <= EPS {
        sweep += TAU;
    }
    let step = if r > ARC_TOLERANCE_MM { 2.0 * (1.0 - ARC_TOLERANCE_MM / r).acos() } else { TAU / 4.0 };
    let n = ((sweep.abs() / step).ceil() as usize).max(1);
    let mut points: Vec<Point> = (1..n)
        .map(|k| {
            let a = a0 + sweep * k as f64 / n as f64;
            Point { x: centre.x + r * a.cos(), y: centre.y + r * a.sin() }
        })
        .collect();
    points.push(end);
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point { Point { x, y } }
    fn run(lines: &[&str]) -> (Interpreter, Vec<Segment>) {
        let mut it = Interpreter::default();
        let mut segs = Vec::new();
        for l in lines { segs.extend(it.execute(l).unwrap().segments); }
        (it, segs)
    }

    #[test]
    fn comments_and_case_are_stripped() {
        assert_eq!(words("g1 x1 (move) y2 ; trailing").unwrap(), vec![('G', 1.0), ('X', 1.0), ('Y', 2.0)]);
        assert_eq!(words("; only a comment").unwrap(), vec![]);
        assert_eq!(words("G1 X").unwrap_err(), GcodeError::BadNumberFormat);
        assert_eq!(words("1 X2").unwrap_err(), GcodeError::ExpectedCommandLetter);
    }

    #[test]
    fn rapid_is_never_lit_and_linear_is_lit_only_with_the_spindle_on() {
        let (_, s) = run(&["G0 X10 S500", "G1 X20 F600", "M3", "G1 X30", "M5", "G1 X40"]);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].laser, None);
        assert_eq!(s[1].laser, None, "spindle not yet on");
        assert_eq!(s[2].laser, Some(Laser { power: 500.0, feed: 600.0 }));
        assert_eq!(s[3].laser, None, "M5 turns it off");
    }

    #[test]
    fn modal_motion_and_values_carry_to_lines_without_a_g_word() {
        let (it, s) = run(&["M4 S300", "G1 X1 Y1 F1200", "X2", "Y5 S0"]);
        assert_eq!(s[1].to, p(2.0, 1.0));
        assert_eq!(s[1].laser.unwrap().feed, 1200.0);
        assert_eq!(s[2].laser, None, "S0 is dark");
        assert_eq!(it.position(), p(2.0, 5.0));
    }

    #[test]
    fn relative_and_inches_and_g92() {
        let (it, s) = run(&["G91 G0 X5 Y5", "X5", "G90 G20 G0 X1", "G21 G92 X0 Y0", "G0 X10"]);
        assert_eq!(s[1].to, p(10.0, 5.0));
        assert_eq!(s[2].to, p(25.4, 5.0));
        assert_eq!(it.position(), p(35.4, 5.0), "G92 made 25.4,5 the work origin");
        let (it, _) = run(&["G0 X10", "G92 X0", "G92.1", "G0 X3"]);
        assert_eq!(it.position(), p(3.0, 0.0));
    }

    #[test]
    fn full_circle_ends_where_it_started_and_stays_on_the_radius() {
        let (_, s) = run(&["G0 X10 Y0", "M3 S1000", "G2 X10 Y0 I-10 J0 F600"]);
        // r = 10 at 0.05 mm: 2·acos(1 − 0.005) ≈ 0.2 rad a chord, so 32 chords and the rapid.
        assert_eq!(s.len(), 33, "linearised to the tolerance: {}", s.len());
        assert_eq!(s.last().unwrap().to, p(10.0, 0.0));
        for seg in &s[1..] {
            let r = (seg.to.x.powi(2) + seg.to.y.powi(2)).sqrt();
            assert!((r - 10.0).abs() < 1e-9);
        }
    }

    #[test]
    fn clockwise_goes_clockwise() {
        // From (10,0) about the origin to (0,-10): a quarter clockwise, not three quarters.
        let (_, s) = run(&["G0 X10 Y0", "G2 X0 Y-10 I-10 J0"]);
        assert!(s.iter().all(|seg| seg.to.x >= -1e-9 && seg.to.y <= 1e-9), "stayed in the fourth quadrant");
        let (_, s) = run(&["G0 X10 Y0", "G3 X0 Y-10 I-10 J0"]);
        assert!(s.iter().any(|seg| seg.to.x < -5.0), "counter-clockwise went the long way round");
    }

    #[test]
    fn arcs_in_relative_mode_end_relative_to_the_start() {
        // From (10,10), X10 Y10 in G91 is (20,20); I10 is always from the start, in any mode.
        let (it, s) = run(&["G0 X10 Y10", "G91 M3 S500 G3 X10 Y10 I10 J0 F600"]);
        assert_eq!(s.last().unwrap().to, p(20.0, 20.0));
        assert_eq!(it.position(), p(20.0, 20.0));
        for seg in &s[1..] {
            let r = ((seg.to.x - 20.0).powi(2) + (seg.to.y - 10.0).powi(2)).sqrt();
            assert!((r - 10.0).abs() < 1e-9, "on the circle about (20,10): {:?}", seg.to);
        }
    }

    #[test]
    fn arcs_in_inches_scale_the_end_and_the_centre() {
        let (it, s) = run(&["G20 G0 X1 Y0", "M3 S500 G2 X0 Y-1 I-1 J0 F10"]);
        assert_eq!(it.position(), p(0.0, -25.4));
        for seg in &s[1..] {
            let r = (seg.to.x.powi(2) + seg.to.y.powi(2)).sqrt();
            assert!((r - 25.4).abs() < 1e-9, "radius 1 in is 25.4 mm: {:?}", seg.to);
        }
        assert_eq!(s[1].laser.unwrap().feed, 254.0, "F is inches/min too");
    }

    #[test]
    fn errors_are_grbls_numbers() {
        let mut it = Interpreter::default();
        assert_eq!(it.execute("G38.2 X1").unwrap_err().code(), 20);
        assert_eq!(it.execute("G0 G1 X1").unwrap_err().code(), 21);
        assert_eq!(it.execute("G2 X1 Y1").unwrap_err().code(), 33);
        assert_eq!(it.execute("G2 X5 Y0 I1 J0").unwrap_err().code(), 33, "end point off the circle");
        assert_eq!(it.execute("Q5").unwrap_err().code(), 20);
    }

    #[test]
    fn program_end_resets_the_spindle_but_not_the_position() {
        let mut it = Interpreter::default();
        it.execute("M3 S100 G1 X5").unwrap();
        assert!(it.execute("M2").unwrap().program_end);
        assert_eq!(it.execute("X9").unwrap().segments[0].laser, None);
        assert_eq!(it.position(), p(9.0, 0.0));
    }

    #[test]
    fn jog_moves_without_changing_modal_state() {
        let mut it = Interpreter::default();
        it.execute("G90 M3 S500 G1 F100").unwrap();
        assert_eq!(it.jog("G91 X5 F3000").unwrap(), p(5.0, 0.0));
        assert_eq!(it.feed(), 100.0);
        assert_eq!(it.execute("X1").unwrap().segments[0].to, p(1.0, 0.0), "still absolute");
    }
}
