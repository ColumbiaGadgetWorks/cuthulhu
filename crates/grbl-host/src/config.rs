// SPDX-License-Identifier: GPL-3.0-or-later
//! `/etc/cuthulhu/grbld.toml`. Every key is optional; a missing file is refused rather than
//! defaulted, so a typo in `--config` is not a daemon quietly listening with settings nobody
//! wrote.

use std::net::IpAddr;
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
    /// Milliseconds without a new line, once something is buffered, before a job that never
    /// sent `M2`/`M30` is cut anyway. A fallback only: a stream that merely stalls this long is
    /// cut as far as it got, so it is kept long, and anything under `MIN_QUIET_TIMEOUT_MS` is
    /// refused.
    pub quiet_timeout_ms: u64,
    /// Milliseconds of silence after which the client is taken to be gone (a laptop asleep, Wi-Fi
    /// dropped) and its connection closed. LightBurn polls `?` several times a second while
    /// connected, so a live one is never this quiet.
    pub client_timeout_ms: u64,
    /// A new connection replaces the current one once that has been silent this long, rather
    /// than being refused until `client_timeout_ms` runs out.
    pub stale_client_ms: u64,
    /// Client addresses (`192.168.1.20`) or networks (`192.168.1.0/24`, `fd00::/8`) allowed to
    /// connect. Empty allows everyone who can reach the port.
    pub allow: Vec<String>,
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
            quiet_timeout_ms: 10_000,
            client_timeout_ms: 30_000,
            stale_client_ms: 5_000,
            allow: Vec::new(),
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
        if c.quiet_timeout_ms < MIN_QUIET_TIMEOUT_MS {
            return Err(format!("quiet_timeout_ms must be at least {MIN_QUIET_TIMEOUT_MS}: a shorter one cuts a job that only paused"));
        }
        if c.client_timeout_ms < 1000 { return Err("client_timeout_ms must be at least 1000".into()); }
        if c.stale_client_ms < 1000 { return Err("stale_client_ms must be at least 1000".into()); }
        c.allow_list()?;
        Ok(c)
    }

    /// `allow`, parsed. Checked once by `parse`, so a daemon never starts on an entry it would
    /// silently fail to match.
    pub fn allow_list(&self) -> Result<Vec<Net>, String> {
        self.allow.iter().map(|a| Net::parse(a)).collect()
    }
}

/// Below this a pause in the stream (LightBurn busy, Wi-Fi hiccup) ends the job early.
pub const MIN_QUIET_TIMEOUT_MS: u64 = 2000;

/// An address with a prefix length: one entry of `allow`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    pub fn parse(text: &str) -> Result<Net, String> {
        let bad = || format!("allow entry `{text}` is not an IP address or address/prefix");
        let (addr, prefix) = match text.trim().split_once('/') {
            Some((a, p)) => (a.parse::<IpAddr>().map_err(|_| bad())?, Some(p.parse::<u8>().map_err(|_| bad())?)),
            None => (text.trim().parse::<IpAddr>().map_err(|_| bad())?, None),
        };
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        if prefix > max { return Err(bad()); }
        Ok(Net { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        // A dual-stack listener reports an IPv4 client as `::ffff:a.b.c.d`.
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        let (a, b, bits) = match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(i)) => (u32::from(n) as u128, u32::from(i) as u128, 32),
            (IpAddr::V6(n), IpAddr::V6(i)) => (u128::from(n), u128::from(i), 128),
            _ => return false,
        };
        let shift = bits - self.prefix as u32;
        shift >= bits || (a >> shift) == (b >> shift)
    }
}

/// Whether `ip` may connect under `allow`: everyone when it is empty.
pub fn allowed(allow: &[Net], ip: IpAddr) -> bool {
    allow.is_empty() || allow.iter().any(|n| n.contains(ip))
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

    #[test]
    fn a_quiet_timeout_short_enough_to_split_a_job_is_refused() {
        assert_eq!(Config::default().quiet_timeout_ms, 10_000);
        assert!(Config::parse("quiet_timeout_ms = 1999").unwrap_err().contains("at least 2000"));
        assert_eq!(Config::parse("quiet_timeout_ms = 2000").unwrap().quiet_timeout_ms, 2000);
    }

    #[test]
    fn allow_entries_are_addresses_or_networks() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let c = Config::parse("allow = [\"192.168.1.0/24\", \"10.0.0.5\", \"fd00::/8\"]").unwrap();
        let nets = c.allow_list().unwrap();
        assert!(allowed(&nets, ip("192.168.1.77")));
        assert!(allowed(&nets, ip("::ffff:192.168.1.77")), "IPv4 on a dual-stack socket");
        assert!(!allowed(&nets, ip("192.168.2.1")));
        assert!(allowed(&nets, ip("10.0.0.5")) && !allowed(&nets, ip("10.0.0.6")));
        assert!(allowed(&nets, ip("fd12::1")) && !allowed(&nets, ip("fe80::1")));
        assert!(allowed(&[], ip("8.8.8.8")), "empty allows everyone");
        assert!(allowed(&[Net::parse("0.0.0.0/0").unwrap()], ip("8.8.8.8")));
        for bad in ["192.168.1.0/33", "lan", "10.0.0.1/x", "::/129"] {
            assert!(Config::parse(&format!("allow = [\"{bad}\"]")).is_err(), "{bad}");
        }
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
        assert_eq!((c.client_timeout_ms, c.stale_client_ms, c.allow), (d.client_timeout_ms, d.stale_client_ms, d.allow));
    }
}
