{
  description = "Library and CLI for reading, rendering, and converting text documents across Markdown, AsciiDoc, HTML, Gemini, and FTML";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      forAllSystems = lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      cargoToml = lib.importTOML ./Cargo.toml;
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          tdoc = pkgs.rustPlatform.buildRustPackage {
            pname = "tdoc";
            inherit (cargoToml.package) version;

            # Only the files that affect the build, so editing e.g. the README
            # does not trigger a rebuild.
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./.cargo
                ./Cargo.toml
                ./Cargo.lock
                ./src
                ./tests
              ];
            };

            cargoLock.lockFile = ./Cargo.lock;

            nativeInstallCheckInputs = [ pkgs.versionCheckHook ];
            doInstallCheck = true;

            meta = {
              inherit (cargoToml.package) description;
              homepage = "https://github.com/roblillack/tdoc";
              license = lib.licenses.mit;
              mainProgram = "tdoc";
            };
          };
          default = self.packages.${system}.tdoc;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.tdoc ];
            packages = with pkgs; [
              clippy
              rustfmt
              rust-analyzer
            ];
          };
        }
      );

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
