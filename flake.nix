{
  description = "phonescan: photograph pages with your phone, fix them with Perspec, assemble them in NAPS2";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};

      # Perspec's own flake only provides a dev shell, so wrap the official AppImage.
      perspec = pkgs.appimageTools.wrapType2 rec {
        pname = "perspec";
        version = "1.2.1.0";
        src = pkgs.fetchurl {
          url = "https://github.com/ad-si/Perspec/releases/download/v${version}/Perspec_x86_64.AppImage";
          hash = "sha256-QQjeliPq8FT6wXfIdYRCrmYaqAzss3ah7rc5nggecW8=";
        };
      };

      python = pkgs.python3.withPackages (ps: [
        ps.aiortc
        ps.cryptography
        ps.pillow
      ]);

      testPython = pkgs.python3.withPackages (ps: [
        ps.aiortc
        ps.cryptography
        ps.pillow
        ps.playwright
      ]);

      phonescan = pkgs.writeShellApplication {
        name = "phonescan";
        runtimeInputs = [
          perspec
          pkgs.naps2
          pkgs.qrencode
        ];
        text = ''
          exec ${python}/bin/python3 -I ${./phonescan.py} "$@"
        '';
      };
    in
    {
      packages.${system} = {
        default = phonescan;
        inherit perspec phonescan;
        naps2 = pkgs.naps2;
      };

      apps.${system}.default = {
        type = "app";
        program = "${phonescan}/bin/phonescan";
      };

      devShells.${system}.default = pkgs.mkShell {
        packages = [
          testPython
          perspec
          pkgs.naps2
          pkgs.qrencode
        ];
        # Headless Chromium for tests/e2e.py
        PLAYWRIGHT_BROWSERS_PATH = "${pkgs.playwright-driver.browsers}";
        PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
      };
    };
}
