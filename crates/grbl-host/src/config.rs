// SPDX-License-Identifier: GPL-3.0-or-later
//! `/etc/cuthulhu/grbld.toml`. Every key is optional; a missing file is refused rather than
//! defaulted, so a typo in `--config` is not a daemon quietly listening with settings nobody
//! wrote.

use std::path::Path;

use driver_core::Tool;
use serde::Deserialize;

/// How the G-code's Y relates to the cutter's, whose origin is the top-left of the media with Y
/// running down it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum YAxis {
    /// LightBurn's origin set to top-left: Y is used as it comes.
    #[default]
    Down,
    /// LightBurn's origin left at front-left (Y up): Y is flipped against `y_flip_height_mm`.
    Up,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where LightBurn connects. GRBL-over-TCP devices answer on the telnet port.
    pub listen: String,
    /// The machine id the cutter is driven as (`cameo1`, `cameo5`).
    pub machine: String,
    /// A device's instance id (`usb:sn:…`) when several of `machine` are attached; empty takes
    /// the first one found.
    pub device: String,
    /// `S` below this never cuts, whatever the spindle says, so LightBurn's low-power framing
    /// and its "fire" button cannot put the blade down.
    pub s_threshold: f64,
    /// The `S` reported as `$30`, and the power that maps to the machine's highest force.
    pub s_max: f64,
    /// Milliseconds without a new line, once something is buffered, before the job is cut.
    pub quiet_timeout_ms: u64,
    pub y_axis: YAxis,
    /// The media length Y is flipped against when `y_axis = "up"`.
    pub y_flip_height_mm: f64,
    /// Feed (mm/min) per step of the cutter's speed setting.
    pub speed_mm_per_min_per_level: f64,
    /// What is in the tool holder: `blade` (with the blade offset) or `pen`.
    pub tool: ToolChoice,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoice { #[default] Blade, Pen }

impl From<ToolChoice> for Tool {
    fn from(t: ToolChoice) -> Tool {
        match t { ToolChoice::Blade => Tool::Blade, ToolChoice::Pen => Tool::Pen }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: "0.0.0.0:23".into(),
            machine: "cameo1".into(),
            device: String::new(),
            // 2 % of the default `$30`: above LightBurn's usual 1 % framing/fire power.
            s_threshold: 20.0,
            s_max: 1000.0,
            quiet_timeout_ms: 1500,
            y_axis: YAxis::Down,
            y_flip_height_mm: 300.0,
            // ponytail: a Silhouette's speed setting is roughly cm/s, so one step is taken as
            // 600 mm/min. Nothing in this repo measures it; correct it here if a hardware run
            // shows otherwise.
            speed_mm_per_min_per_level: 600.0,
            tool: ToolChoice::Blade,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("could not be read ({e})"))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text)
            // The first line only: toml's `Display` quotes the offending source line after it.
            .map_err(|e| e.to_string().lines().next().unwrap_or_default().to_string())?;
        if !(c.s_max > 0.0) { return Err("s_max must be above 0".into()); }
        if !(c.speed_mm_per_min_per_level > 0.0) { return Err("speed_mm_per_min_per_level must be above 0".into()); }
        if !(c.y_flip_height_mm > 0.0) { return Err("y_flip_height_mm must be above 0".into()); }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_is_every_default() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.listen, "0.0.0.0:23");
        assert_eq!(c.machine, "cameo1");
        assert_eq!(c.y_axis, YAxis::Down);
    }

    #[test]
    fn keys_parse_and_unknown_ones_are_refused() {
        let c = Config::parse("y_axis = \"up\"\ny_flip_height_mm = 600\ntool = \"pen\"\ns_threshold = 5").unwrap();
        assert_eq!((c.y_axis, c.y_flip_height_mm, c.tool, c.s_threshold), (YAxis::Up, 600.0, ToolChoice::Pen, 5.0));
        assert!(Config::parse("lisen = \"x\"").is_err(), "a misspelt key is not silently a default");
        assert!(Config::parse("s_max = 0").is_err());
    }

    /// The commented file `install.sh` puts in /etc must parse, and say what the defaults are.
    #[test]
    fn the_shipped_config_is_the_defaults() {
        let c = Config::parse(include_str!("../pi/grbld.toml")).unwrap();
        let d = Config::default();
        assert_eq!((c.listen, c.machine, c.device), (d.listen, d.machine, d.device));
        assert_eq!((c.s_threshold, c.s_max, c.quiet_timeout_ms), (d.s_threshold, d.s_max, d.quiet_timeout_ms));
        assert_eq!((c.y_axis, c.y_flip_height_mm, c.tool), (d.y_axis, d.y_flip_height_mm, d.tool));
        assert_eq!(c.speed_mm_per_min_per_level, d.speed_mm_per_min_per_level);
    }
}
