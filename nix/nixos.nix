self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.gitup;
in
{
  options.programs.gitup = {
    enable = lib.mkEnableOption "gitup, a backup tool for GitHub repositories";
    package = lib.mkOption {
      type = lib.types.package;
      # Built with the system's own packages, so nothing is downloaded twice.
      default = pkgs.callPackage "${self}/nix/package.nix" { };
      defaultText = lib.literalMD "gitup, built with the system's packages";
      description = "The gitup package to install.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
  };
}
