<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Set up a new Raspberry Pi for cuthulhu-grbld

From a blank SD card to cutting from LightBurn. Testing notes are in `TESTING.md`; the full
reference is `docs/lightburn.md`.

## Part 1: Flash the SD card with Raspberry Pi Imager

1. Install **Raspberry Pi Imager** from raspberrypi.com/software and open it.
2. **Choose Device:** your Pi model. It needs a Pi 3, 4, 5 or Zero 2 W for 64-bit.
3. **Choose OS:** *Raspberry Pi OS (other)* → **Raspberry Pi OS Lite (64-bit)**.
4. **Choose Storage:** your SD card. Everything on it will be erased.
5. Click **Next**, then **Edit Settings**:
   - **General tab:**
     - Hostname: `cutter`
     - Username `pi`, with a password you'll remember
     - Wi-Fi: your network name and password, and your Wireless LAN country. Skip this if you'll
       use Ethernet, which is more reliable for cutting.
     - Locale: your time zone
   - **Services tab:**
     - Tick **Enable SSH**, then choose **Allow public-key authentication only**.
     - Paste your SSH public key into the box. It's a single line starting with `ssh-ed25519` or
       `ssh-rsa`, usually from a `.pub` file in your `.ssh` folder.
6. Click **Save**, then **Yes**, and let it write and verify the card.
7. Put the card in the Pi, connect Ethernet if you're using it, and power it on. Give it about
   2 minutes for the first boot.
8. Plug the **Silhouette Cameo** into the Pi over USB and turn it on.
9. From your computer, check that you can log in:

   ```sh
   ssh pi@cutter.local
   ```

## Part 2: Install cuthulhu-grbld

Once you're logged in to the Pi (`pi@cutter`), paste this. The build takes 10–30 minutes on the Pi.

```sh
sudo apt-get update && sudo apt-get install -y git build-essential pkg-config libudev-dev
curl -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
git clone -b grbl-listener https://github.com/ColumbiaGadgetWorks/cuthulhu.git && cd cuthulhu
cargo build --release --locked -p grbl-host
cp target/release/cuthulhu-grbld crates/grbl-host/pi/
sudo crates/grbl-host/pi/install.sh
```

The install script creates a `cuthulhu` system account, installs the service with its config at
`/etc/cuthulhu/grbld.toml`, starts it on port 23, and prints the Pi's IP address. If
`cuthulhu-web` is installed, it's stopped and disabled, because only one program can hold the
cutter's USB connection. Unplug the Cameo's USB cable and plug it back in once.

To check it's running:

```sh
systemctl status cuthulhu-grbld
```

To watch its log:

```sh
journalctl -u cuthulhu-grbld -f
```

To update later, run `git pull` in the `cuthulhu` folder, then the last three install commands
again. Your `/etc/cuthulhu/grbld.toml` is kept.

## Part 3: Connect LightBurn

1. In LightBurn, go to **Devices → Create Manually** and set:
   - Controller: **GRBL**
   - Connection: **Ethernet/TCP**
   - Address: `cutter.local` or the IP the installer printed, port **23**
   - Size: **295 ×** the length of your vinyl (mm)
   - Origin: **Top-left**
   - Auto-home: **off**
2. In **Edit → Device Settings**, set **S-value max** to **1000** and turn off
   **Laser on when framing**.
3. LightBurn should show **Idle**. Load vinyl on the Cameo, draw a 20 mm square near the top-left,
   set it to **Line** mode at 30 % power and 30 mm/s, and click **Start**.

Anyone who can reach port 23 can drive the cutter. On a shared network, set `allow` in
`/etc/cuthulhu/grbld.toml` to the addresses of the computers that run LightBurn, then run
`sudo systemctl restart cuthulhu-grbld`.
