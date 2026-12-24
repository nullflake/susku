{
  lib,
  rustPlatform,
  pkg-config,
  pipewire,
  wireplumber,
}:

rustPlatform.buildRustPackage {
  pname = "susku";
  inherit ((lib.importTOML ../Cargo.toml).package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.lock
      ../Cargo.toml
      ../src
      ../tests
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  strictDeps = true;
  nativeBuildInputs = [
    pkg-config
    rustPlatform.bindgenHook
  ];
  buildInputs = [ pipewire ];

  # The tests start a sound server of their own.
  nativeCheckInputs = [
    pipewire
    wireplumber
  ];

  meta = {
    description = "Push-to-talk for Linux that keeps every microphone muted until you hold a button";
    homepage = "https://github.com/nullflake/susku";
    license = lib.licenses.mit;
    mainProgram = "susku";
    platforms = lib.platforms.linux;
  };
}
