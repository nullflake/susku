# The module on a whole system, with a sound card and a USB mouse.
{
  name = "susku";

  nodes.machine =
    { pkgs, ... }:
    {
      imports = [ ./module.nix ];

      services.susku = {
        enable = true;
        buttons = [
          {
            device = "/dev/input/by-id/usb-QEMU_QEMU_USB_Mouse_1-event-mouse";
            key = "BTN_EXTRA";
          }
        ];
      };

      services.pipewire = {
        enable = true;
        alsa.enable = true;
      };

      services.getty.autologinUser = "alice";
      users.users.alice.isNormalUser = true;

      environment.systemPackages = [
        pkgs.acl
        pkgs.alsa-utils
      ];

      virtualisation.qemu.options = [
        "-audiodev none,id=sound"
        "-device intel-hda"
        "-device hda-micro,audiodev=sound"
        "-device usb-mouse,id=mouse,serial=1"
      ];
    };

  testScript = ''
    mouse = "/dev/input/by-id/usb-QEMU_QEMU_USB_Mouse_1-event-mouse"
    status = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 susku status'"

    def systemctl(arguments):
        machine.succeed(f"systemctl --user --machine=alice@ {arguments}")

    def qmp(command, arguments):
        assert machine.qmp_client
        return machine.qmp_client.send(command, arguments)["return"]

    def monitor(command):
        qmp("human-monitor-command", {"command-line": command})

    def button(down):
        [index] = [m["index"] for m in qmp("query-mice", {}) if m["name"] == "QEMU HID Mouse"]
        monitor(f"mouse_set {index}")
        event = {"type": "btn", "data": {"button": "extra", "down": down}}
        qmp("input-send-event", {"events": [event]})

    def expect(state, timeout=10):
        # This is the switch of the sound card itself.
        switch = {"muted": "off", "open": "on"}[state]
        machine.wait_until_succeeds(f"amixer -c 0 sget Capture | grep -F '[{switch}]'", timeout)
        machine.wait_until_succeeds(f"{status} | grep -Fx 'Microphones: {state}'", timeout)

    machine.wait_for_unit("user@1000.service")
    machine.wait_for_unit("susku.service", "alice")

    with subtest("The microphone is muted from the start"):
        machine.wait_until_succeeds("amixer -c 0 sget Capture")
        expect("muted")

    with subtest("Only the configured device can be read"):
        users = machine.succeed("getfacl --absolute-names /dev/input/event* | grep -c user:alice")
        assert int(users) == 1, users
        machine.succeed(f"getfacl --absolute-names $(realpath {mouse}) | grep user:alice:rw-")

    with subtest("It is open while the button is held"):
        button(True)
        expect("open")
        button(False)
        expect("muted")

    with subtest("It does not stay open without the mouse"):
        button(True)
        expect("open")
        monitor("device_del mouse")
        expect("muted")
        monitor("device_add usb-mouse,id=mouse,serial=1")

    with subtest("The mouse works again"):
        machine.wait_until_succeeds(f"{status} | grep -Ex '  BTN_EXTRA on {mouse}: talk'", 10)
        button(True)
        expect("open")

    with subtest("It does not stay open when the service is killed"):
        systemctl("kill --signal=KILL susku.service")
        expect("muted")
        # The button is still held, but it could have been pressed at any time.
        button(False)
        button(True)
        expect("open")

    with subtest("Nor when the service hangs"):
        systemctl("kill --signal=STOP susku.service")
        expect("muted", 60)
        button(False)
        button(True)
        expect("open")

    with subtest("Nor when the session manager starts anew"):
        button(False)
        systemctl("restart wireplumber.service")
        expect("muted")
        button(True)
        expect("open")

    with subtest("Nor when the service ends"):
        systemctl("stop susku.service")
        machine.wait_until_succeeds("amixer -c 0 sget Capture | grep -F '[off]'")
        machine.fail("journalctl | grep -F 'may still be open'")

    with subtest("System users do not run it"):
        machine.succeed("systemctl start user@0.service")
        machine.fail("systemctl --user --machine=root@ is-active susku.service")
  '';
}
