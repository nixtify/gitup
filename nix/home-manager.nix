self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.gitup;
  toml = pkgs.formats.toml { };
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
    settings = lib.mkOption {
      inherit (toml) type;
      default = { };
      example = {
        destination = "/mnt/backup/gitup";
        keep_versions = 5;
      };
      description = ''
        Contents of `~/.config/gitup/config.toml`. Leave this empty to change settings inside
        gitup, because it cannot write to a file that is managed by Nix.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    xdg.configFile."gitup/config.toml" = lib.mkIf (cfg.settings != { }) {
      source = toml.generate "gitup.toml" cfg.settings;
    };
  };
}
