{
  description = "Flaker: Interactive TUI manager for NixOS Flakes";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      lib = nixpkgs.lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f system nixpkgs.legacyPackages.${system});
      cargoToml = lib.importTOML ./Cargo.toml;

      # Overlay for consuming flaker as pkgs.flaker in other flakes
      overlay = final: prev: {
        flaker = self.packages.${final.stdenv.hostPlatform.system}.default;
      };

      mkFlaker =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = cargoToml.package.name;
          version = cargoToml.package.version;
          src = pkgs.lib.cleanSourceWith {
            src = self;
            filter =
              path: type:
              let
                baseName = baseNameOf (toString path);
              in
              !(pkgs.lib.hasPrefix "." baseName)
              && baseName != "target"
              && baseName != "assets"
              && baseName != "dist"
              && baseName != "result";
          };

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          nativeBuildInputs = [
            pkgs.installShellFiles
          ];

          nativeCheckInputs = [ pkgs.git ];

          postInstall = ''
            installManPage man/flaker.1
            installShellCompletion --cmd flaker \
              --bash completions/flaker.bash \
              --fish completions/flaker.fish \
              --zsh completions/_flaker
          '';

          meta = with pkgs.lib; {
            description = "Interactive TUI manager for NixOS Flakes";
            homepage = "https://github.com/tw1xale/flaker";
            license = licenses.mit;
            mainProgram = "flaker";
            maintainers = [ ];
          };
        };
    in
    {
      overlays.default = overlay;

      packages = forAllSystems (
        system: pkgs:
        let
          flakerPkg = mkFlaker pkgs;
        in
        {
          default = flakerPkg;
          flaker = flakerPkg;
        }
      );

      apps = forAllSystems (
        system: pkgs:
        let
          flakerPkg = self.packages.${system}.default;
        in
        {
          default = {
            type = "app";
            program = "${flakerPkg}/bin/flaker";
            meta = flakerPkg.meta;
          };
          flaker = {
            type = "app";
            program = "${flakerPkg}/bin/flaker";
            meta = flakerPkg.meta;
          };
        }
      );

      devShells = forAllSystems (
        system: pkgs: {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rust-analyzer
              clippy
              rustfmt
              pkg-config
              git
              nix
            ];

            RUST_SRC_PATH = "${pkgs.rust.packages.stable.rustPlatform.rustLibSrc}";
          };
        }
      );

      formatter = forAllSystems (system: pkgs: pkgs.nixfmt);
    };
}
