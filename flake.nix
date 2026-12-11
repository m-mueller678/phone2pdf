{
  description = "phonescan: photograph pages with your phone, crop and clean them up on the desktop, export a PDF";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      lib = pkgs.lib;

      # Loaded at runtime by winit/glutin (dlopen), so they go on the rpath.
      runtimeLibs = with pkgs; [
        vulkan-loader # wgpu: Vulkan, falling back to
        libGL # EGL/OpenGL (libglvnd; drivers come from /run/opengl-driver on NixOS)
        libxkbcommon
        wayland
        libx11
        libxcursor
        libxrandr
        libxi
      ];

      phonescan = pkgs.rustPlatform.buildRustPackage {
        pname = "phonescan";
        version = "0.1.0";
        src = lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [
            ./Cargo.toml
            ./Cargo.lock
            ./src
          ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.aws-lc ]; # TLS for the relay connection (aws-lc-sys links the system copy)
        postFixup = ''
          patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/phonescan
        '';
        meta.mainProgram = "phonescan";
      };

      testPython = pkgs.python3.withPackages (ps: [
        ps.pillow
        ps.playwright
      ]);
    in
    {
      packages.${system}.default = phonescan;

      apps.${system}.default = {
        type = "app";
        program = lib.getExe phonescan;
      };

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ phonescan ];
        packages = [
          pkgs.cargo
          pkgs.rustc
          pkgs.clippy
          pkgs.rustfmt
          testPython
        ];
        LD_LIBRARY_PATH = lib.makeLibraryPath runtimeLibs;
        # Headless Chromium for tests/e2e.py
        PLAYWRIGHT_BROWSERS_PATH = "${pkgs.playwright-driver.browsers}";
        PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
      };
    };
}
