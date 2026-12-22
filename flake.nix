{
  description = "Back up your GitHub repositories, version by version";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      eachSystem =
        build:
        lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: build nixpkgs.legacyPackages.${system});
    in
    {
      packages = eachSystem (pkgs: rec {
        gitup = pkgs.callPackage ./nix/package.nix { };
        default = gitup;
      });

      overlays.default = final: _: {
        gitup = final.callPackage ./nix/package.nix { };
      };

      nixosModules.default = import ./nix/nixos.nix self;
      homeModules.default = import ./nix/home-manager.nix self;

      checks = eachSystem (pkgs: {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        nixos =
          (lib.nixosSystem {
            modules = [
              self.nixosModules.default
              {
                nixpkgs.pkgs = pkgs;
                boot.isContainer = true;
                system.stateVersion = lib.trivial.release;
                programs.gitup.enable = true;
              }
            ];
          }).config.system.path;
      });

      devShells = eachSystem (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = with pkgs; [
            clippy
            rustfmt
            rust-analyzer
            gh
          ];
        };
      });

      formatter = eachSystem (pkgs: pkgs.nixfmt-tree);
    };
}
