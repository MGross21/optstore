{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib)
    concatMapStringsSep
    concatStrings
    filterAttrs
    hasPrefix
    mapAttrsToList
    optionalString
    ;

  cfg = config.optstore;
  inherit (cfg) user;
  hm = config.home-manager.users.${user} or null;
  hmFiles = if hm == null then { } else hm.home.file;
  hmPackages = if hm == null then [ ] else hm.home.packages ++ [ hm.home.sessionVariablesPackage ];
  hmAgents = if hm == null then { } else hm.launchd.agents;

  stripNulls =
    v:
    if builtins.isAttrs v then
      lib.mapAttrs (_: stripNulls) (filterAttrs (_: x: x != null) v)
    else if builtins.isList v then
      map stripNulls v
    else
      v;

  toTOML =
    value:
    let
      key = k: if builtins.match "[A-Za-z0-9_-]+" k != null then k else builtins.toJSON k;
      inline =
        v:
        if builtins.isAttrs v then
          "{ ${lib.concatStringsSep ", " (mapAttrsToList (k: x: "${key k} = ${inline x}") v)} }"
        else if builtins.isList v then
          "[ ${concatMapStringsSep ", " inline v} ]"
        else
          builtins.toJSON v;
      section =
        path: attrs:
        let
          plain = filterAttrs (_: v: !builtins.isAttrs v) attrs;
          tables = filterAttrs (_: builtins.isAttrs) attrs;
        in
        optionalString (path != [ ]) "[${concatMapStringsSep "." key path}]\n"
        + concatStrings (mapAttrsToList (k: v: "${key k} = ${inline v}\n") plain)
        + concatStrings (mapAttrsToList (k: v: "\n" + section (path ++ [ k ]) v) tables);
      clean = stripNulls value;
      text = section [ ] clean;
    in
    assert builtins.fromTOML text == clean;
    text;

  renderValue =
    drv:
    let
      value = if builtins.isString drv.value then builtins.fromJSON drv.value else drv.value;
      cmd = drv.buildCommand or "";
    in
    if lib.hasInfix "toml" cmd then toTOML value else builtins.toJSON (stripNulls value);

  outOfStoreTarget =
    drv: builtins.match "ln -s '?([^']*)'? \\$out[[:space:]]*" (drv.buildCommand or "");

  isDrv = v: builtins.isAttrs v && v ? drvPath;

  fileEntry =
    f:
    let
      src = f.source;
      exec = if f.executable != null then f.executable else src.executable or false;
      text = t: {
        type = "text";
        text = t;
        executable = exec;
      };
      link = target: {
        type = "symlink";
        inherit target;
      };
    in
    if f.text != null then
      text f.text
    else if isDrv src && src ? text && (src.destination or "") == "" then
      text src.text
    else if isDrv src && src ? value then
      text (renderValue src)
    else if isDrv src && outOfStoreTarget src != null then
      link (lib.head (outOfStoreTarget src))
    else if builtins.isString src && hasPrefix builtins.storeDir src then
      link src
    else if builtins.isPath src && builtins.readFileType src == "regular" then
      text (builtins.readFile src)
    else
      null;

  enabledFiles = filterAttrs (
    _: f: f.enable && f.target != "Library/Fonts/.home-manager-fonts-version"
  ) hmFiles;
  appsDir = if hm == null then null else hm.targets.darwin.linkApps.directory or null;
  rendered = lib.mapAttrs' (
    _: f:
    let
      name = lib.removePrefix "./" f.target;
    in
    {
      inherit name;
      value =
        if name == appsDir then
          {
            type = "symlink";
            target = "@profile@/Applications";
          }
        else
          fileEntry f;
    }
  ) enabledFiles;

  isTextDrv = p: p ? text && p ? destination;
  packages = lib.filter (p: !lib.hasPrefix "darwin-" (p.name or "") && (p.name or "") != "brew") (
    hmPackages ++ config.environment.systemPackages
  );

  prebuilt = map (p: {
    path = p.outPath;
    inherit (p.optstore) url hash files;
  }) (lib.filter (p: p ? optstore) packages);

  aerospace = config.services.aerospace;
  regenerated = lib.optional (aerospace.enable && aerospace.settings != { }) {
    path = ((pkgs.formats.toml { }).generate "aerospace.toml" (stripNulls aerospace.settings)).outPath;
    destination = "";
    text = toTOML aerospace.settings;
    executable = false;
  };
in
{
  options.optstore = {
    user = lib.mkOption {
      type = lib.types.str;
      default = config.system.primaryUser;
      defaultText = lib.literalExpression "config.system.primaryUser";
      description = "User whose environment the manifest describes.";
    };

    substituters = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "https://cache.nixos.org" ];
      description = "Binary caches optstore fetches from, in order.";
    };

    trustedPublicKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=" ];
      description = "Signing keys accepted on narinfo files from {option}`optstore.substituters`.";
    };

    manifest = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      readOnly = true;
      description = "Evaluation-only description of the user environment: package store paths, prebuilt downloads (`passthru.optstore` of a package), home files, launch agents, defaults scripts, font packages and Brewfile.";
    };
  };

  config.optstore.manifest = {
    caches = cfg.substituters;
    keys = cfg.trustedPublicKeys;
    packages = map (p: p.outPath) (lib.filter (p: !isTextDrv p) packages);
    generated =
      lib.unique (
        map (p: {
          path = p.outPath;
          inherit (p) destination text;
          executable = p.executable or false;
        }) (lib.filter isTextDrv packages)
      )
      ++ regenerated;
    inherit prebuilt;
    files = filterAttrs (_: v: v != null) rendered;
    unresolved = lib.attrNames (filterAttrs (_: v: v == null) rendered);
    launchAgents =
      lib.mapAttrs (_: a: a.text) (filterAttrs (_: a: a.enable) config.environment.userLaunchAgents)
      // lib.mapAttrs' (_: a: {
        name = "${a.config.Label}.plist";
        value = lib.generators.toPlist { escape = true; } a.config;
      }) (filterAttrs (_: a: a.enable) hmAgents);
    defaults = {
      user =
        lib.replaceStrings [ ''launchctl asuser "$(id -u -- ${user})" sudo --user=${user} -- '' ] [ "" ]
          config.system.activationScripts.userDefaults.text;
      system = config.system.activationScripts.defaults.text;
    };
    fonts = map (p: p.outPath) config.fonts.packages;
    brewfile = lib.optionalString config.homebrew.enable config.homebrew.brewfile;
  };
}
