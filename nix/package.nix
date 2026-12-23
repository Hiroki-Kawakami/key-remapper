{ lib, rustPlatform }:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "key-remapper";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  postInstall = ''
    contents=$out/Applications/KeyRemapper.app/Contents
    mkdir -p $contents/MacOS
    substitute ${./Info.plist} $contents/Info.plist --replace-fail @version@ ${finalAttrs.version}
    mv $out/bin/key-remapper $contents/MacOS/key-remapper
    ln -s $contents/MacOS/key-remapper $out/bin/key-remapper
  '';
})
