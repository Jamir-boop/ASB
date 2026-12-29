{
  lib,
  rustPlatform,
  makeWrapper,
  pkg-config,
  wrapGAppsHook4,
  gtk4,
  libadwaita,
  xdg-utils,
  openssl,
  pipewire,
  alsa-utils,
}:

let
  package = lib.importJSON ../package.json;
  # The files that each package of ASB has. The programs come from this build.
  runtimeFiles = lib.remove "programs/" package.files;
  # The programs that ASB starts: the certificate, the app links, and the sounds.
  tools = lib.makeBinPath [
    xdg-utils
    openssl
    pipewire
    alsa-utils
  ];
in
rustPlatform.buildRustPackage {
  pname = "asb";
  version = package.version;
  src = lib.cleanSource ../.;

  # The crates read files of the whole repository.
  cargoRoot = "rust";
  buildAndTestSubdir = "rust";
  cargoLock.lockFile = ../rust/Cargo.lock;
  cargoBuildFlags = [
    "-p"
    "asb"
    "-p"
    "asb-board"
    "-p"
    "asb-tray"
  ];
  # The tests need sockets, a display, and the tools of a desktop. .github/workflows/test.yml runs them.
  doCheck = false;

  nativeBuildInputs = [
    makeWrapper
    pkg-config
    wrapGAppsHook4
  ];
  buildInputs = [
    gtk4
    libadwaita
  ];

  # The hook fills gappsWrapperArgs only before the fixup phase, so postFixup wraps the launcher by hand.
  dontWrapGApps = true;

  # These programs run only with this store, so no other machine can get them, and the package has no archive for another system. The list of the
  # release hashes stays: with it, ASB gets the archives for the other machines of a group from a member.
  postInstall = ''
    for file in ${lib.escapeShellArgs runtimeFiles} programs/sha256.json; do
      mode=644
      if [ -x "$file" ]; then mode=755; fi
      install -Dm$mode "$file" "$out/lib/asb/$file"
    done
    mv $out/bin $out/lib/asb/bin
    # The Codex plugin can start only a program in its own folder.
    mkdir -p $out/lib/asb/bridge/bin
    ln $out/lib/asb/bin/asb $out/lib/asb/bridge/bin/asb
    mkdir -p $out/share/gnome-shell/extensions
    cp -r $out/lib/asb/gnome-shell $out/share/gnome-shell/extensions/asb@jamir-boop.github.io
    install -Dm644 assets/icons/local.asb.AgentSwitchBoard.svg \
      $out/share/icons/hicolor/scalable/apps/local.asb.AgentSwitchBoard.svg
    # Exec is a store path: a desktop session outside NixOS can lack the profile bin folder in PATH.
    install -Dm644 /dev/stdin $out/share/applications/local.asb.AgentSwitchBoard.desktop <<EOF
    [Desktop Entry]
    Type=Application
    Name=ASB
    GenericName=Agent Switch Board
    Exec=$out/bin/asb
    Icon=$out/share/icons/hicolor/scalable/apps/local.asb.AgentSwitchBoard.svg
    Terminal=false
    StartupWMClass=local.asb.AgentSwitchBoard
    Categories=Development;
    EOF
  '';

  # ASB_INSTALLED_LAUNCHER makes the tray, the user service, and the autostart entry start this wrapper again.
  # `asb-tray --probe` opens GTK and Libadwaita by name and does not link them, so the fixup phase removes their folders from the program.
  postFixup = ''
    patchelf --add-rpath ${
      lib.makeLibraryPath [
        gtk4
        libadwaita
      ]
    } $out/lib/asb/bin/asb-tray
    makeWrapper $out/lib/asb/scripts/asb $out/bin/asb \
      --set ASB_SYSTEM_INSTALL 1 \
      --set ASB_INSTALLED_LAUNCHER $out/bin/asb \
      --prefix PATH : ${tools} \
      "''${gappsWrapperArgs[@]}"
  '';

  meta = {
    description = "Local session switch board for Codex and Claude Desktop Code";
    homepage = "https://github.com/Jamir-boop/ASB";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "asb";
  };
}
