{
  config,
  lib,
  pkgs,
  ...
}:

let
  inherit (lib) mkOption types;

  cfg = config.services.susku;

  button = types.submodule {
    options = {
      device = mkOption {
        # Without anything that has a meaning in a udev rule.
        type = types.strMatching "/dev/input/[^]\"*?[|\\[:cntrl:]]+";
        example = "/dev/input/by-id/usb-Vendor_Mouse_SERIAL-event-mouse";
        description = ''
          The device that has the button, by a name that stays the same, such as
          one in {file}`/dev/input/by-id`. All programs of the logged-in user
          can read what is typed or clicked on it.
        '';
      };

      key = mkOption {
        type = types.either types.str (types.ints.between 1 767);
        example = "BTN_EXTRA";
        description = "The name or the code of the button, as {command}`susku detect` shows it.";
      };

      action = mkOption {
        type = types.enum [
          "talk"
          "mute"
          "toggle"
        ];
        default = "talk";
        description = ''
          `talk` opens the microphones while the button is held. `mute` mutes
          them while it is held, whatever else would open them. `toggle` opens
          or mutes them with every press.
        '';
      };
    };
  };

  # Checked by the program itself while the system is built.
  settings =
    pkgs.runCommand "susku.toml"
      {
        source = (pkgs.formats.toml { }).generate "susku.toml" {
          inherit (cfg) releaseDelayMs holdLimitSeconds buttons;
        };
      }
      ''
        SUSKU_CONFIG=$source ${lib.getExe cfg.package} check
        cp $source $out
      '';

  devices = lib.unique (map (button: lib.removePrefix "/dev/" button.device) cfg.buttons);
in
{
  options.services.susku = {
    enable = lib.mkEnableOption "Susku, which keeps every microphone muted until a button is held";

    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./package.nix { }";
      description = "The Susku package to use.";
    };

    buttons = mkOption {
      type = types.listOf button;
      default = [ ];
      description = "The buttons, on any number of devices.";
    };

    releaseDelayMs = mkOption {
      type = types.ints.between 0 10000;
      default = 0;
      example = 200;
      description = "Milliseconds that the microphones stay open after a talk button is released.";
    };

    holdLimitSeconds = mkOption {
      type = types.ints.between 0 86400;
      default = 0;
      example = 300;
      description = ''
        Seconds after which a talk button that is still held no longer counts,
        such as one that something lies on. 0 means no limit.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = !lib.any (device: builtins.match "input/event[0-9]+" device != null) devices;
        message = "services.susku.buttons needs names such as those in /dev/input/by-id, because the number of an event device can change with every start.";
      }
    ];

    environment.systemPackages = [ cfg.package ];

    # Only rules that sort before 73-seat-late.rules can use uaccess, and only
    # those after 60-persistent-input.rules know the names.
    services.udev.packages = lib.optional (devices != [ ]) (
      pkgs.writeTextDir "lib/udev/rules.d/70-susku.rules" (
        lib.concatMapStrings (device: ''
          SUBSYSTEM=="input", KERNEL=="event*", SYMLINK=="${device}", TAG+="uaccess"
        '') devices
      )
    );

    systemd.user.services.susku = {
      description = "Push-to-talk for all microphones";
      wantedBy = [ "default.target" ];
      after = [
        "pipewire.service"
        "wireplumber.service"
      ];

      # Not for the user of a login screen.
      unitConfig.ConditionUser = "!@system";
      startLimitIntervalSec = 0;

      environment.SUSKU_CONFIG = "${settings}";

      serviceConfig = {
        Type = "notify";
        ExecStart = "${lib.getExe cfg.package} run";
        # Whatever has happened, no microphone stays open.
        ExecStopPost = "-${lib.getExe cfg.package} mute-all";
        TimeoutStopSec = "3s";
        Restart = "on-failure";
        RestartSec = "1s";
        WatchdogSec = "20s";
        RuntimeDirectory = "susku";
        RuntimeDirectoryMode = "0700";

        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = "read-only";
        RestrictAddressFamilies = [ "AF_UNIX" ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        SystemCallArchitectures = "native";
      };
    };
  };
}
