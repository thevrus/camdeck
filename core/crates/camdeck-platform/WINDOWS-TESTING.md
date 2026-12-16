# Windows backend: hardware checklist

The Windows backend (`src/windows.rs`, `src/windows/`) was written on macOS. The compiler has checked it for
`x86_64-pc-windows-msvc` and its logic passes host tests against a fake KS device, but **no line of it has
talked to Windows or a camera**. Each item below is an assumption that only hardware can confirm. Record
pass/fail and paste the probe output for anything that fails.

Needs: Windows 10 1607+ or 11, Rust with the MSVC toolchain, an Insta360 Link (or other camera with a
profile in `Sources/UVCKit/Resources/Profiles/`), and ideally one plain UVC webcam. Run from a normal
(non-admin) terminal unless a step says otherwise.

```
cd core
cargo test -p camdeck-platform
cargo run -p camdeck-platform --example windows_probe > probe.txt
```

The dump is read-only. Compare against macOS with the same camera where a step says "matches macOS".

## 1. Discovery

- [ ] Every plugged-in USB camera is listed once; built-in MIPI and virtual cameras (OBS, Snap) are not.
- [ ] VID:PID and name are right. `serial=` shows the USB serial for a camera that has one and `None`
      for one that does not (check against USBView / macOS System Information).
- [ ] `CT` / `PU` show real unit IDs and `bmControls`, and at least one `XU unit … -> KS node Some(n)` line
      appears for the Insta360. **If CT/PU IDs are 0 and no XU lines appear**, the hub descriptor read
      failed and the KS-probe fallback ran: note the hub type (root, external, dock, USB4/Thunderbolt).
- [ ] Repeat on a USB 2 port, a USB 3 port and behind an external hub.
- [ ] A camera with an IR sensor (Windows Hello) or two video functions: note how many entries appear and
      whether both carry sensible topologies.

## 2. Extension units (the part the app depends on)

- [ ] Each XU's KS node is found (`Some(n)`). Note `n` against the unit ID: they are expected to differ.
- [ ] `len=` for every selector is two bytes that match macOS GET_LEN (Insta360 `xu9`: sel 30 → `01 00`,
      sel 9 / 25 / 27 / 29 → `02 00`).
- [ ] `cur=[…]` bytes match macOS for the same camera state.
- [ ] `info=` is `03` for read/write selectors. (Unverified: usbvideo may not answer BASICSUPPORT on XU nodes.)
- [ ] `min` / `max` / `res` / `def`: compare with macOS GET_MIN/MAX/RES/DEF. The `step|min|max` layout is
      taken from librealsense, not from Microsoft; a mismatch here means `ks::parse_xu_range` is wrong.
- [ ] Write round trip, Insta360 exposure mode (selector 30: 1 manual, 2 auto):
      `windows_probe -- xu-set 0 faf1672d-b71b-4793-8c91-7b1c9b7f95f8 30 01`, then `… 30 02`.
      `after` shows the new byte and the picture changes. **Never write selector 17** (USB mode switch).
- [ ] HDR read-modify-write (selector 27, 2 bytes, bit 2): read `cur`, write it back with bit 2 flipped.

## 3. Standard controls

For each line of the dump (`brightness Cur=[..] Min=[..] …`):

- [ ] `Cur`, `Min`, `Max`, `Res`, `Def` match macOS for brightness, contrast, hue, saturation, sharpness,
      gamma, wb-temp, backlight, gain, powerline, zoom, focus, roll. (Zoom / focus are assumed 1:1.)
- [ ] `exposure`: values are 100 µs units rounded to whole stops (…78, 156, 313, 625…). macOS shows the
      exact value; Windows can only show the nearest power of two. Confirm that is the only difference.
- [ ] `ae-mode`: `Cur=[2]` in auto, `[1]` in manual; `Res=[3]`.
      `set 0 ae-mode 1` then `set 0 ae-mode 2` switches the camera. **Check whether switching to manual
      changes the exposure** (it may snap to a whole stop; macOS keeps the device's value).
- [ ] `set 0 exposure 156` while auto exposure is on leaves auto on; while manual it changes the picture.
- [ ] `wb-auto`, `focus-auto`: `Cur` 1/0 follows the camera; `set 0 wb-auto 0`, `set 0 wb-temp 5000` work.
- [ ] `pantilt` (Insta360 Link or another PTZ camera):
      - `Cur` is in arc-seconds and matches macOS; `Min`/`Max`/`Res` match macOS (`Res` is 3600 at best).
      - `set 0 pantilt 36000 -18000` moves to +10° / −5° in one motion and reads back the same.
      - Move the gimbal off centre, restart the probe, and report whether a second `set` is one diagonal
        move (combined `KSPROPERTY_CAMERACONTROL_PANTILT` in use) or pan-then-tilt (separate properties).
- [ ] `Info`: `[3]` for writable controls, `[7]` for exposure / focus / wb-temp while their auto is on.

## 4. While another app streams

- [ ] Start a Teams / Zoom / Camera-app preview, then run the probe: enumeration, every read and one
      write (`set 0 brightness …`) still work, and the other app's video does not glitch or stop.
      **This is the central unverified claim**: that a second KS filter handle may be opened beside the
      Frame Server's. If `OPEN FAILED` appears only while streaming, the fix is to obtain `IKsControl`
      from `MFCreateDeviceSource` instead of `CreateFile`; report the error code.
- [ ] The camera LED stays off when only the probe runs (no stream is started).
- [ ] Turn off Settings → Privacy & security → Camera → "Let desktop apps access your camera" and run
      the probe. Record whether open/read/write still work.
- [ ] Standard user versus "Run as administrator": no difference expected.

## 5. Unplug and replug

- [ ] Unplug mid-session (add a pause, or run `set` after unplugging): the error is `device is gone`, not
      `OS error 0x…`. If an HRESULT is printed instead, add its Win32 code to `ks::is_gone`.
- [ ] Replug and rerun: the camera is found again and the XU node is resolved again.
- [ ] Insta360 mode switch / firmware re-enumeration: the old handle reports gone, a new enumerate works.

## 6. Threads

- [ ] Call the backend from two threads at once (e.g. a UI thread reading while a worker writes) for a
      minute: no hang, no crossed replies. (The handle is synchronous; the I/O manager serializes it.)

## What to send back

`probe.txt`, the Windows build (`winver`), the camera model and firmware, the hub/port type, and for every
failed box the exact line of output.
