<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# cuthulhu-grbld: cut from LightBurn on a Silhouette

The full reference is `docs/lightburn.md`. This is the short version for testing.

## Install (once)

1. **Flash the Pi** with Raspberry Pi Imager:
   - OS: Raspberry Pi OS Lite (64-bit)
   - Hostname: `cutter`
   - SSH: on
   - Wi-Fi: set it, or plug in Ethernet
2. **Plug the Cameo 1 into the Pi** over USB and turn it on.
3. **SSH in** (`ssh pi@cutter.local`) and paste this. The build takes 10–30 minutes on the Pi.

   ```sh
   sudo apt-get update && sudo apt-get install -y git build-essential pkg-config libudev-dev
   curl -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
   git clone -b grbl-listener https://github.com/ColumbiaGadgetWorks/cuthulhu.git && cd cuthulhu
   cargo build --release --locked -p grbl-host
   cp target/release/cuthulhu-grbld crates/grbl-host/pi/
   sudo crates/grbl-host/pi/install.sh
   ```

   At the end it prints the Pi's IP address. Unplug the cutter's USB cable and plug it back in once.

## Set up LightBurn (once)

**Devices → Create Manually**, then:

| Setting | Value |
|---|---|
| Controller | GRBL |
| Connection | Ethernet/TCP |
| Address | the Pi's IP address, port 23 |
| Size | 295 × length of your vinyl (mm) |
| Origin | Top-left |
| Auto-home | off |

**Edit → Device Settings:**

- **S-value max:** 1000
- **Laser on when framing:** off

## Use it

1. Load vinyl into the Cameo using its own load button.
2. Draw or import your design in LightBurn, near the top-left.
3. Set every layer to **Line** mode, never Fill or Image.
   - **Power % = blade force:** 30 % is a good start for vinyl. 100 % is the maximum force, 33.
   - **Speed:** about 10 mm/s per cutter speed step, so 30 mm/s is speed 3.
4. Click **Start**. The Pi cuts once LightBurn has finished sending the job.
5. **Stop** cancels the job. **Pause** waits until the end of the current layer.
6. If LightBurn shows **Alarm**, read the message in its console, then click **Unlock**.

**Things that don't work:**

- **Frame** and **jog** don't move the head.
- There's no Home button.
- Load and unload the vinyl on the cutter itself.

**If something goes wrong,** run `journalctl -u cuthulhu-grbld -f` on the Pi to see its log.

## First-cut checks

Tick these in `apps/desktop/MANUAL-CHECKLIST.md` ("LightBurn via `cuthulhu-grbld`") as they pass:

1. LightBurn connects and shows **Idle**.
2. A 20 mm square placed near LightBurn's top-left cuts near the top-left of the vinyl, not
   mirrored, and 20 mm across.
3. A layer at 30 % / 30 mm/s cuts the vinyl but not the backing.
4. **Stop** during a long layer stops the cutter.
5. A layer that takes longer than a minute finishes without a timeout.
6. Pulling the laptop off the network mid-send cuts nothing, and LightBurn reconnects without
   restarting the Pi.
