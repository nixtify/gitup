{
  lib,
  rustPlatform,
  pkg-config,
  wrapGAppsHook4,
  aws-lc,
  gtk4,
  gtk4-layer-shell,
  gh,
  git,
  git-lfs,
}:
let
  manifest = (lib.importTOML ../Cargo.toml).package;
in
rustPlatform.buildRustPackage {
  pname = manifest.name;
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.lock
      ../Cargo.toml
      ../data
      ../src
      ../tests
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [
    pkg-config
    wrapGAppsHook4
  ];
  buildInputs = [
    aws-lc
    gtk4
    gtk4-layer-shell
  ];
  nativeCheckInputs = [
    git
    git-lfs
  ];

  postInstall = ''
    id=io.github.nixtify.gitup
    install -Dm644 data/$id.desktop -t $out/share/applications
    install -Dm644 data/$id.svg -t $out/share/icons/hicolor/scalable/apps
    install -Dm644 data/$id.metainfo.xml -t $out/share/metainfo
  '';

  # Appended, so that the versions from the user's own system win.
  preFixup = ''
    gappsWrapperArgs+=(--suffix PATH : ${
      lib.makeBinPath [
        gh
        git
        git-lfs
      ]
    })
  '';

  meta = {
    inherit (manifest) description;
    homepage = manifest.repository;
    license = lib.licenses.mit;
    mainProgram = "gitup";
    platforms = lib.platforms.linux;
  };
}
