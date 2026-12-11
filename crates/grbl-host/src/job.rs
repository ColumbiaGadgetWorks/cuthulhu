// SPDX-License-Identifier: GPL-3.0-or-later
//! A received program turned into what `cutplan::plan_cut` takes.
//!
//! The G-code arrives as moves; the cut path takes `DocumentPasses`. Building those directly —
//! rather than a `Document` to plan — keeps one route to the cutter: whatever this produces goes
//! through `plan_cut`, so preflight judges exactly what is cut, as it does for every other caller.

use cutplan::{DocumentPass, DocumentPasses, PassKey, PassSelection, PlannedShape};
use document::NodeId;
use driver_core::{MachineProfile, Settings, Tool};
use geometry::{Point, Polyline, Rect};

use crate::config::YAxis;
use crate::gcode::Segment;

/// How the laser's words become a cutter's settings.
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    pub s_threshold: f64,
    pub s_max: f64,
    /// The highest force the machine takes (`SETTINGS_RANGES.force.max`).
    pub max_force: u32,
    /// The machine's speed ceiling (`MachineCaps::speed_max`).
    pub speed_max: u32,
    pub mm_per_min_per_level: f64,
    pub y_axis: YAxis,
    pub y_flip_height_mm: f64,
    pub tool: Tool,
}

impl Mapping {
    /// `force = clamp(round(S / S_max × max_force), 1, max_force)`.
    pub fn force(&self, power: f64) -> u32 {
        let f = (power / self.s_max * self.max_force as f64).round();
        (f.max(1.0) as u32).min(self.max_force)
    }

    /// Feed in mm/min to the machine's speed step, within what the machine has.
    pub fn speed(&self, feed: f64) -> u32 {
        let s = (feed / self.mm_per_min_per_level).round();
        (s.max(1.0) as u32).min(self.speed_max.max(1))
    }

    fn cuts(&self, seg: &Segment) -> Option<(u32, u32)> {
        seg.laser.filter(|l| l.power >= self.s_threshold).map(|l| (self.force(l.power), self.speed(l.feed)))
    }

    fn map(&self, p: Point) -> Point {
        match self.y_axis {
            YAxis::Down => p,
            YAxis::Up => Point { x: p.x, y: self.y_flip_height_mm - p.y },
        }
    }
}

/// A program ready for `plan_cut`: its passes and the selection that cuts all of them in order.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedProgram {
    pub passes: DocumentPasses,
    pub selections: Vec<PassSelection>,
}

/// The passes in `segments`, one per run of moves sharing a force and speed, in the order they
/// arrived — a LightBurn layer at a time, since LightBurn sends its layers one after another.
/// `None` when nothing in the program cuts (framing, or a program run dark).
///
/// A run that returns to settings an earlier run used is still a pass of its own: merging it
/// back would cut it out of the order the operator set in LightBurn.
pub fn build(segments: &[Segment], m: &Mapping, machine_id: &str, profile: &MachineProfile) -> Option<PlannedProgram> {
    let mut passes: Vec<(u32, u32, Vec<Polyline>)> = Vec::new();
    let mut open: Option<Polyline> = None;
    let close = |open: &mut Option<Polyline>, passes: &mut Vec<(u32, u32, Vec<Polyline>)>| {
        if let (Some(poly), Some(last)) = (open.take(), passes.last_mut()) {
            last.2.push(poly);
        }
    };
    for seg in segments {
        let Some((force, speed)) = m.cuts(seg) else {
            close(&mut open, &mut passes);
            continue;
        };
        if seg.from == seg.to { continue; }
        if passes.last().is_none_or(|p| (p.0, p.1) != (force, speed)) {
            close(&mut open, &mut passes);
            passes.push((force, speed, Vec::new()));
        }
        let (from, to) = (m.map(seg.from), m.map(seg.to));
        match open.as_mut() {
            Some(poly) if poly.last() == Some(&from) => poly.push(to),
            _ => {
                close(&mut open, &mut passes);
                open = Some(vec![from, to]);
            }
        }
    }
    close(&mut open, &mut passes);
    passes.retain(|p| !p.2.is_empty());
    if passes.is_empty() {
        return None;
    }

    let mut node = 0u64;
    let mut doc_passes = Vec::new();
    let mut selections = Vec::new();
    for (index, (force, speed, polylines)) in passes.into_iter().enumerate() {
        // A preset key because a pass here is exactly a material setting: one force and speed.
        // The id is per program, so two passes with equal settings stay two passes.
        let key = PassKey::Preset(Some(format!("grbl-{}", index + 1)));
        let shapes = polylines
            .into_iter()
            .map(|poly| {
                node += 1;
                PlannedShape { node_id: NodeId(node), polylines: vec![poly] }
            })
            .collect();
        doc_passes.push(DocumentPass { key: key.clone(), shapes, weed: Vec::new() });
        selections.push(PassSelection {
            key,
            settings: Settings { speed: Some(speed), force: Some(force), repeat_count: 1, track_enhancing: false, tool: m.tool },
        });
    }
    Some(PlannedProgram {
        passes: DocumentPasses {
            passes: doc_passes,
            skipped_not_cut: 0,
            doc_revision: 0,
            // Named so preflight's wrong-machine rule has something to compare: the daemon is
            // configured for one machine, and a cutter answering as another is refused.
            machine_id: Some(machine_id.to_string()),
            artboard: Rect { x: 0.0, y: 0.0, w: profile.width_mm, h: profile.height_mm },
            mirror: false,
            registration: None,
        },
        selections,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcode::Interpreter;

    fn mapping() -> Mapping {
        Mapping {
            s_threshold: 20.0, s_max: 1000.0, max_force: 33, speed_max: 10,
            mm_per_min_per_level: 600.0, y_axis: YAxis::Down, y_flip_height_mm: 300.0, tool: Tool::Blade,
        }
    }
    fn profile() -> MachineProfile {
        MachineProfile { id: "cameo1".into(), name: "Cameo".into(), width_mm: 295.0, height_mm: 2999.0 }
    }
    fn segs(lines: &[&str]) -> Vec<Segment> {
        let mut it = Interpreter::default();
        lines.iter().flat_map(|l| it.execute(l).unwrap().segments).collect()
    }
    fn p(x: f64, y: f64) -> Point { Point { x, y } }

    #[test]
    fn power_and_feed_map_to_force_and_speed_within_the_machine() {
        let m = mapping();
        assert_eq!(m.force(1000.0), 33);
        assert_eq!(m.force(500.0), 17);
        assert_eq!(m.force(1.0), 1, "never below 1");
        assert_eq!(m.force(5000.0), 33, "never past the machine");
        assert_eq!(m.speed(3000.0), 5);
        assert_eq!(m.speed(60000.0), 10, "clamped to the Cameo 1's ceiling");
        assert_eq!(m.speed(0.0), 1);
    }

    #[test]
    fn connected_moves_are_one_polyline_and_a_rapid_breaks_it() {
        let s = segs(&["G0 X10 Y10", "M3 S500 G1 X20 F1200", "Y20", "G0 X50", "G1 X60"]);
        let prog = build(&s, &mapping(), "cameo1", &profile()).unwrap();
        assert_eq!(prog.passes.passes.len(), 1);
        let shapes = &prog.passes.passes[0].shapes;
        assert_eq!(shapes.len(), 2);
        assert_eq!(shapes[0].polylines[0], vec![p(10.0, 10.0), p(20.0, 10.0), p(20.0, 20.0)]);
        assert_eq!(shapes[1].polylines[0], vec![p(50.0, 20.0), p(60.0, 20.0)]);
        let s = &prog.selections[0].settings;
        assert_eq!((s.force, s.speed), (Some(17), Some(2)));
    }

    #[test]
    fn each_change_of_settings_is_a_pass_in_arrival_order() {
        let s = segs(&[
            "M3 S1000 G1 X10 F600", "S300 X20", "S1000 X30",
        ]);
        let prog = build(&s, &mapping(), "cameo1", &profile()).unwrap();
        let forces: Vec<_> = prog.selections.iter().map(|s| s.settings.force.unwrap()).collect();
        assert_eq!(forces, vec![33, 10, 33]);
        let keys: Vec<_> = prog.selections.iter().map(|s| s.key.to_string()).collect();
        assert_eq!(keys, vec!["preset:grbl-1", "preset:grbl-2", "preset:grbl-3"]);
        assert_eq!(prog.passes.passes[1].shapes[0].polylines[0], vec![p(10.0, 0.0), p(20.0, 0.0)]);
    }

    #[test]
    fn low_power_and_dark_programs_cut_nothing() {
        let framing = segs(&["M4 S10 G1 X10 Y0 F6000", "Y10", "X0", "Y0", "M5"]);
        assert_eq!(build(&framing, &mapping(), "cameo1", &profile()), None);
        assert_eq!(build(&segs(&["G0 X5", "G1 X9"]), &mapping(), "cameo1", &profile()), None);
    }

    #[test]
    fn y_up_flips_against_the_configured_height() {
        let m = Mapping { y_axis: YAxis::Up, y_flip_height_mm: 100.0, ..mapping() };
        let prog = build(&segs(&["G0 Y10", "M3 S500 G1 X5 F600"]), &m, "cameo1", &profile()).unwrap();
        assert_eq!(prog.passes.passes[0].shapes[0].polylines[0], vec![p(0.0, 90.0), p(5.0, 90.0)]);
    }
}
