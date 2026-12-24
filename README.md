# Susku

Susku keeps your microphones muted until you hold a button. It mutes the microphones themselves, so it works with every program and every desktop that uses PipeWire. *Susku* is Turkish for "silence".

## Features

- **Every microphone:** of sound cards, webcams and headsets, also of those that are connected later. A virtual source, such as a noise filter, is only controlled while it is the default source
- **Any button:** of mice, keyboards and game controllers, to talk while it is held, to mute while it is held, or to toggle
- **Muted whatever happens:** when the device with the button is unplugged, when PipeWire or its session manager restarts or hangs, and when Susku itself ends, crashes or hangs
- **Together with your desktop:** if you unmute the default microphone there, all of them stay open until you use a button or choose another default
- **Light:** it sleeps almost all the time, and moving the mouse does not wake it up

## Before you rely on it

- **Your programs can read the device:** Susku needs access to the device with the button, and so every program of yours gets it. With a keyboard, that includes your passwords, so a mouse button is the better choice.
- **The button keeps its function:** a browser still goes forward when you hold `BTN_EXTRA`, for example. Choose a button that does nothing else.
- **Protection from accidents, not from programs:** any program of yours can unmute a microphone, just as you can.
- **Only PipeWire:** a program that opens a sound card directly is not covered.

## Install

Susku is developed and tested on NixOS, with PipeWire 1.6 and WirePlumber 0.5. To see how a button is called, press it while this runs:

```sh
sudo nix run github:nullflake/susku -- detect
```

Add the flake input:

```nix
inputs.susku = {
  url = "github:nullflake/susku";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

Then enable the module, which installs the command, gives the logged-in user access to the devices and starts a systemd user service. This needs `inputs` in `specialArgs`.

```nix
{ inputs, ... }:
{
  imports = [ inputs.susku.nixosModules.default ];

  services.susku = {
    enable = true;
    buttons = [
      {
        device = "/dev/input/by-id/usb-Vendor_Mouse_SERIAL-event-mouse";
        key = "BTN_EXTRA";
      }
    ];
  };
}
```

Connect the device again or restart the computer once, so that you get access to it. An invalid configuration stops the build.

Bluetooth devices are not in `/dev/input/by-id`, so you only see a number that can change, such as `/dev/input/event25`. Look up the name of the device in `/sys/class/input/event25/device/name`, give it a path that stays, and use `/dev/input/my-mouse` in the configuration:

```nix
services.udev.packages = [
  (pkgs.writeTextDir "lib/udev/rules.d/61-my-mouse.rules" ''
    SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="My Mouse", SYMLINK+="input/my-mouse"
  '')
];
```

## Configuration

These are the options of the module, as Susku reads them without it from `~/.config/susku/config.toml`, or from the file in `SUSKU_CONFIG`:

```toml
releaseDelayMs = 200              # Optional, stay open for a moment after the release
holdLimitSeconds = 300            # Optional, mute if a button is held for longer than this

[[buttons]]
device = "/dev/input/by-id/usb-Vendor_Mouse_SERIAL-event-mouse"
key = "BTN_EXTRA"

[[buttons]]
device = "/dev/input/by-id/usb-Vendor_Mouse_SERIAL-event-mouse"
key = "BTN_SIDE"
action = "toggle"                 # Optional, talk, mute or toggle
```

A button that mutes counts for more than all others while it is held. Without the module, something has to start `susku run` with your session, and you need read access to the devices; [nix/module.nix](nix/module.nix) shows a service and a udev rule for that.

## Command line

```sh
susku status
susku status --follow
susku mute
susku unmute
susku toggle
```

These work while the service runs, and `status --follow` suits a status bar. After `susku unmute`, the microphones stay open until you use a talk button or the default source changes. Run `susku help` for all commands.

For a mute key on your keyboard, use `susku toggle` instead of `wpctl set-mute`. PipeWire 1.6 sometimes tells an outdated state after such a short command, and then a key press gets lost.

## Build from source

You need Cargo and Rust 1.89 or later, pkg-config, libclang and the development files of PipeWire. The tests also need WirePlumber. `nix develop` provides all of them.

```sh
cargo test
cargo build --release
```

`cargo test -- --ignored` runs the tests with virtual input devices, which need write access to `/dev/uinput`. `nix flake check` tests the whole system in a virtual machine.

## License

[MIT](LICENSE)
