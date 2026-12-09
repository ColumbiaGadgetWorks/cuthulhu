<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Cutting from LightBurn (`cuthulhu-grbld`)

`cuthulhu-grbld` runs on the computer the cutter is plugged into — usually a Raspberry Pi — and
answers on the network as a GRBL 1.1 laser controller. LightBurn sends it a job as it would to a
networked diode laser; the daemon reads the G-code into passes and cuts them through the same
planning and preflight as the rest of cuthulhu (`cutplan::plan_cut`).

It replaces `cuthulhu-web` on that computer: only one process can hold the cutter's USB, so the
installer stops and disables `cuthulhu-web`, and the unit is marked as conflicting with it.

## Install on the Pi

Put the `cuthulhu-grbld` binary built for the Pi next to the files in `crates/grbl-host/pi/`
(plus `apps/web/pi/60-cuthulhu-web.rules`, or run from a checkout where the script finds it), then:

```sh
sudo ./install.sh
```

It installs `/usr/local/bin/cuthulhu-grbld`, `/etc/cuthulhu/grbld.toml` (kept on upgrade), the
udev rule that lets the `cuthulhu` account open the cutter, and `cuthulhu-grbld.service`
(port 23 through `CAP_NET_BIND_SERVICE`, restarted on failure). Logs: `journalctl -u cuthulhu-grbld`.

To try it with no cutter: `cuthulhu-grbld --listen 127.0.0.1:2323 --output cut.bin` writes the
bytes the cutter would have been sent to `cut.bin` (`--dry-run` alone writes
`cuthulhu-grbld-dry-run.bin`). `cargo run -p grbl-host --example grbl-send -- 127.0.0.1:2323 job.gc`
streams a G-code file to it the way LightBurn does.

## LightBurn device setup

Devices → Create Manually:

| Setting | Value |
|---|---|
| Controller | **GRBL** |
| Connection | **Ethernet/TCP** |
| Address | the Pi's IP address (or host name), port **23** |
| Width × Height | **295** × the length of media you load (mm). 295 mm is the Original Cameo's reach. |
| Origin | **Top-left** (rear-left). The cutter's origin is the top-left of the media, Y running down it. Not yet checked on hardware: see the first-cut check below. |
| Auto-home on startup | off |

Then in Edit → Device Settings:

- **S-value max: 1000** (the daemon reports `$30=1000`; change `s_max` in the config to match if you
  use another value).
- **Laser mode: on**, and **Constant Power Mode** (`M3`) for the cut layers. `M4` works too, but
  power only ever means blade force here, so there is nothing for dynamic power to do.

If you would rather leave LightBurn's origin at front-left, set `y_axis = "up"` and
`y_flip_height_mm` to the bed height you gave LightBurn, and the daemon flips Y against it.

## Layer settings for vinyl

Use **Line** mode only. Fill, Offset Fill and Image are scan modes for a beam; with a blade they cut
the material to ribbons. (A crosshatch fill is fine with a sketch pen in the holder — set
`tool = "pen"`.)

A layer's **power** is the blade force, and its **speed** is the cutter's speed setting:

- `force = round(S / 1000 × 33)`, clamped to 1…33. So power % × 0.33:

  | Power % | 10 | 20 | 30 | 40 | 50 | 60 | 70 | 80 | 90 | 100 |
  |---|---|---|---|---|---|---|---|---|---|---|
  | Force | 3 | 7 | 10 | 13 | 17 | 20 | 23 | 26 | 30 | 33 |

- `speed = round(feed mm/min ÷ 600)`, i.e. about **10 mm/s per speed step**, clamped to 1…10 on the
  Original Cameo. So 30 mm/s ≈ speed 3, 50 mm/s ≈ speed 5, 100 mm/s and above = 10.
  (`speed_mm_per_min_per_level` changes the 600; the ratio is an estimate, not a measurement.)
- Power below 2 % (`s_threshold = 20`) never lowers the blade. That keeps LightBurn's framing and
  its Fire button from cutting. Set a real cut layer well above it. In Device Settings, turn off
  **Laser on when framing**, or keep the Fire / framing power below 2 %: anything at or above the
  threshold on a `G1` is a cut.
- Passes > 1 in a layer arrive as the same moves sent again, and are cut again.

Each layer becomes its own pass with its own force and speed, cut in the order LightBurn sends them
(the layer order in the Cuts / Layers list), all in one session, so the media is fed out once at
the end. Neighbouring layers with the same force and speed arrive as one run of moves and become
one pass; give them different settings if they must stay apart.

## What happens to a job

- Every line is answered at once with `ok` or `error:N`; the cut runs on its own.
- A job ends on `M2`/`M30` (LightBurn ends every job with one). Only as a fallback for a sender
  that never sends one, a job is cut once no new line has arrived for `quiet_timeout_ms` (10 s)
  *while the client keeps polling*; LightBurn's console then says the job did not end with `M2`.
  Status reports `Run` while a job is arriving, waiting or cutting, and `Idle` only once the cutter
  is done.
- A job still arriving when LightBurn disconnects (laptop asleep, Wi-Fi dropped, a client silent
  past `client_timeout_ms`) is dropped, never cut: the Cameo feeds the media out after a cut, so
  the rest of the job would land on fresh vinyl. Send it again.
- Before cutting, cuthulhu's preflight checks the job: inside the 295 mm × media area, settings in
  range, the right machine. A job it refuses is not cut: the daemon goes to **Alarm** and LightBurn's
  console shows the reason (`[MSG:Not cut: …]`). Click **Unlock** (`$X`) to clear it.
- **Stop** (soft reset, Ctrl-X) drops whatever is buffered and cancels the cut. If the cutter is
  not seen to come to rest, the daemon goes to Alarm and says so: check the cutter, then Unlock. **Pause** (`!`)
  holds the job: one not yet started waits, and one cutting stops at the next layer boundary.
  **Resume** (`~`) continues.
- One LightBurn at a time; a second connection is told so and closed. A connection that has been
  silent for `stale_client_ms` (5 s) is taken to be gone, and a new one replaces it.

## Security

The daemon has no sign-in. Anyone who can reach port 23 can drive the cutter and lower the blade.
Run it only on a network you trust, and set `allow` to the addresses or subnet of the computers
that run LightBurn, e.g. `allow = ["192.168.1.0/24"]`.

## What does not translate

- **Framing** and **jogging** are accepted but do not move the head. The Silhouette drivers can only
  move the head as part of a cut, so there is no blade-up travel to send on its own. A job with no
  cutting moves answers `[MSG:No cutting moves in this job …]`.
- **Pause mid-layer**: the cutter takes a layer's bytes in one go, so a pause takes effect at the
  next layer, not instantly. Stop cancels between transmit chunks and status polls; the Silhouette
  has no documented abort command, so moves already in its buffer may still run.
- **Home**, **Go to origin** and media **load/unload** macros: neither Silhouette driver has a
  home or a load/unload command, so `$H` only clears an alarm and there are no `$LOAD`/`$UNLOAD`
  commands. Load the media on the cutter itself.
- The status position is the last point LightBurn asked for, not a measured one; the Silhouette
  reports no position.
- Settings written from LightBurn's machine-settings dialog (`$30=…` and the like) are accepted and
  ignored; `/etc/cuthulhu/grbld.toml` is what the daemon runs on.
- Z, overrides (feed/power/rapid), `G2`/`G3` with `R` (LightBurn uses `I`/`J`), probing and
  coordinate systems other than `G54`/`G92` are not supported.

## Configuration

`/etc/cuthulhu/grbld.toml` (another path with `--config`). Every key is optional:

| Key | Default | Meaning |
|---|---|---|
| `listen` | `"0.0.0.0:23"` | Address and port LightBurn connects to. `--listen` overrides it. |
| `machine` | `"cameo1"` | `cameo1` (Original Cameo) or `cameo5` (Cameo 5 Alpha). |
| `device` | `""` | A cutter's instance id (`usb:sn:…`) when several of that machine are attached. |
| `s_threshold` | `20` | `S` below this never cuts. |
| `s_max` | `1000` | Reported as `$30`; `S` at this value is force 33. |
| `quiet_timeout_ms` | `10000` | With no `M2`: time without a new line, while the client keeps polling, before the job is cut. At least 2000. |
| `client_timeout_ms` | `30000` | Silence after which the client is disconnected. |
| `stale_client_ms` | `5000` | Silence after which a new connection replaces the current one. |
| `allow` | `[]` | Addresses or networks that may connect; empty allows all. |
| `y_axis` | `"down"` | `"up"` flips Y against `y_flip_height_mm`. |
| `y_flip_height_mm` | `300` | Bed height for `y_axis = "up"`. |
| `speed_mm_per_min_per_level` | `600` | Feed per cutter speed step. |
| `tool` | `"blade"` | `"pen"` drops the blade-offset correction. |

## First cut on new hardware

Not yet verified on a real cutter (tracked in `apps/desktop/MANUAL-CHECKLIST.md`):

1. LightBurn connects, shows `Idle`, and its console shows the GRBL banner.
2. A 20 mm square placed near LightBurn's top-left is cut near the top-left of the media
   (origin and Y direction), the right way round, and 20 mm across.
3. A layer at 30 % / 30 mm/s cuts vinyl but not the backing; adjust the power table if not.
4. Stop during a long layer stops the cutter (or the daemon says it could not confirm it).
5. A job longer than a minute per layer completes without a timeout.
