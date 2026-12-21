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
    concatStringsSep
    elemAt
    filter
    filterAttrs
    hasPrefix
    isAttrs
    isDerivation
    isList
    isPath
    isString
    mapAttrs
    mapAttrsToList
    optional
    optionalString
    removePrefix
    replaceStrings
    splitString
    unique
    ;

  cfg = config.optstore;
  inherit (cfg) user;
  hm = config.home-manager.users.${user} or { };

  profileDirs = lib.sort (a: b: lib.stringLength a > lib.stringLength b) (
    unique (
      config.environment.profiles
      ++ [ "/etc/profiles/per-user/${user}" ]
      ++ optional (hm ? home) hm.home.profileDirectory
    )
  );
  localize = replaceStrings (profileDirs ++ [ "/etc/ssl/certs/ca-certificates.crt" ]) (
    map (_: "@profile@") profileDirs ++ [ "/etc/ssl/cert.pem" ]
  );

  dedupeExport =
    line:
    let
      m = builtins.match ''export ([A-Z_]+)=("?)([^"]*)("?)'' line;
      name = elemAt m 0;
      sep = if name == "NIX_PROFILES" then " " else ":";
      value = concatStringsSep sep (unique (splitString sep (elemAt m 2)));
    in
    if m == null || !lib.hasInfix "@profile@" line then
      line
    else
      "export ${name}=${elemAt m 1}${value}${elemAt m 3}";
  keepInheritedPath =
    line:
    if hasPrefix "export OPTSTORE_PATH=" line then
      "${line}\nexport PATH=$OPTSTORE_PATH\${PATH:+:$PATH}"
    else
      line;
  setEnvironment = config.system.build.setEnvironment;
  environmentText = lib.pipe setEnvironment.text [
    (replaceStrings [ "export PATH=" ] [ "export OPTSTORE_PATH=" ])
    localize
    (splitString "\n")
    (map (l: keepInheritedPath (dedupeExport l)))
    (concatStringsSep "\n")
  ];

  enabledEtc = filterAttrs (_: e: e.enable) config.environment.etc;
  etcText = name: enabledEtc.${name}.text or null;
  zprofileFooter = ''

    if [ -n "''${OPTSTORE_PATH-}" ]; then
      typeset -U path
      path=(''${(s.:.)OPTSTORE_PATH} $path)
    fi
  '';
  shell = filterAttrs (_: v: v != null) {
    ".zshenv" = etcText "zshenv";
    ".zprofile" = lib.mapNullable (t: t + zprofileFooter) (etcText "zprofile");
    ".zshrc" = etcText "zshrc";
    ".bashrc" = etcText "bashrc";
    ".bash_profile" = etcText "bashrc";
  };
  handledEtc = [
    "zshenv"
    "zprofile"
    "zshrc"
    "bashrc"
    "terminfo"
    "ssl/certs/ca-certificates.crt"
    "sudoers.d/10-nix-darwin-extra-config"
    "ssh/sshd_config.d/099-host-keys.conf"
    "ssh/sshd_config.d/101-authorized-keys.conf"
  ];
  isBlank = s: builtins.match "[[:space:]]*" s != null;
  unmanagedEtc = lib.attrNames (
    filterAttrs (
      n: e: !lib.elem n handledEtc && !hasPrefix "nix/" n && !(e.text != null && isBlank e.text)
    ) enabledEtc
  );

  stripNulls =
    v:
    if isAttrs v then
      mapAttrs (_: stripNulls) (filterAttrs (_: x: x != null) v)
    else if isList v then
      map stripNulls v
    else
      v;

  toTOML =
    value:
    let
      key = k: if builtins.match "[A-Za-z0-9_-]+" k != null then k else builtins.toJSON k;
      inline =
        v:
        if isAttrs v then
          "{ ${concatStringsSep ", " (mapAttrsToList (k: x: "${key k} = ${inline x}") v)} }"
        else if isList v then
          "[ ${concatMapStringsSep ", " inline v} ]"
        else
          builtins.toJSON v;
      section =
        path: attrs:
        let
          plain = filterAttrs (_: v: !isAttrs v) attrs;
          tables = filterAttrs (_: isAttrs) attrs;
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
      value = if isString drv.value then builtins.fromJSON drv.value else drv.value;
    in
    if lib.hasInfix "toml" (drv.buildCommand or "") then
      toTOML value
    else
      builtins.toJSON (stripNulls value);

  outOfStoreTarget =
    drv: builtins.match "ln -s '?([^']*)'? \\$out[[:space:]]*" (drv.buildCommand or "");

  textEntry = executable: text: {
    type = "text";
    text = localize text;
    inherit executable;
  };
  linkEntry = target: {
    type = "symlink";
    target = localize target;
  };

  fileEntries =
    name: f:
    let
      src = f.source;
      exec = if f.executable != null then f.executable else src.executable or false;
      one = value: { ${name} = value; };
    in
    if f.text != null then
      one (textEntry exec f.text)
    else if isDerivation src && src ? text && (src.destination or "") == "" then
      one (textEntry exec src.text)
    else if isDerivation src && src ? value then
      one (textEntry exec (renderValue src))
    else if isDerivation src && outOfStoreTarget src != null then
      one (linkEntry (lib.head (outOfStoreTarget src)))
    else if isString src && hasPrefix builtins.storeDir src then
      one (linkEntry src)
    else if isPath src && lib.pathIsRegularFile src then
      one (textEntry exec (builtins.readFile src))
    else if isPath src && lib.pathIsDirectory src then
      lib.listToAttrs (
        map (p: {
          name = "${name}/${removePrefix "${toString src}/" (toString p)}";
          value = textEntry exec (builtins.readFile p);
        }) (lib.filesystem.listFilesRecursive src)
      )
    else
      one null;

  appsTarget =
    let
      darwin = hm.targets.darwin or { };
    in
    if darwin.copyApps.enable or false then
      {
        inherit (darwin.copyApps) directory;
        type = "copy";
      }
    else if darwin.linkApps.enable or false then
      {
        inherit (darwin.linkApps) directory;
        type = "symlink";
      }
    else
      null;

  enabledFiles = filterAttrs (
    _: f: f.enable && f.target != "Library/Fonts/.home-manager-fonts-version"
  ) (hm.home.file or { });
  rendered = lib.concatMapAttrs (
    _: f:
    let
      name = removePrefix "./" f.target;
    in
    if appsTarget != null && name == appsTarget.directory then
      {
        ${name} = {
          inherit (appsTarget) type;
          target = "@profile@/Applications";
        };
      }
    else
      fileEntries name f
  ) enabledFiles;

  isTextDrv = p: p ? text && p ? destination;
  hmPackages = optional (hm ? home) hm.home.sessionVariablesPackage ++ hm.home.packages or [ ];
  packages = filter (p: !hasPrefix "darwin-" (p.name or "") && (p.name or "") != "brew") (
    hmPackages ++ config.environment.systemPackages
  );
  unfree = filter (p: !(p.meta.license.free or true)) packages;

  textDrvEntry = p: {
    path = p.outPath;
    inherit (p) destination;
    text = localize p.text;
    executable = p.executable or false;
  };

  aerospace = config.services.aerospace;
  regenerated =
    optional (aerospace.enable && aerospace.settings != { }) {
      path = ((pkgs.formats.toml { }).generate "aerospace.toml" (stripNulls aerospace.settings)).outPath;
      destination = "";
      text = toTOML aerospace.settings;
      executable = false;
    }
    ++ optional (shell != { }) {
      path = setEnvironment.outPath;
      destination = "";
      text = environmentText;
      executable = false;
    };

  enabledHmAgents = filterAttrs (_: a: a.enable) (hm.launchd.agents or { });
  daemons = filterAttrs (
    n: d:
    d.serviceConfig != { }
    && !lib.elem n [
      "activate-system"
      "nix-daemon"
    ]
  ) config.launchd.daemons;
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
      description = "Evaluation-only description of the user environment: package store paths, prebuilt downloads (`passthru.optstore` of a package), home files, shell init, launch agents, defaults scripts, font packages, Brewfile and what optstore cannot apply.";
    };
  };

  config.optstore.manifest = {
    caches = cfg.substituters;
    keys = cfg.trustedPublicKeys;
    packages = map (p: p.outPath) (filter (p: !isTextDrv p) packages);
    generated = unique (map textDrvEntry (filter isTextDrv packages)) ++ regenerated;
    prebuilt = map (p: {
      path = p.outPath;
      inherit (p.optstore) url hash files;
    }) (filter (p: p ? optstore) packages);
    files = filterAttrs (_: v: v != null) rendered;
    shell = mapAttrs (_: t: localize (replaceStrings [ "__ETC_" ] [ "__OPTSTORE_ETC_" ] t)) shell;
    unresolved = lib.attrNames (filterAttrs (_: v: v == null) rendered);
    unsupported =
      map (p: "package ${lib.getName p}: unfree, not in public binary caches") unfree
      ++ map (n: "environment.etc.${n}: /etc is not managed") unmanagedEtc
      ++ map (n: "launchd.daemons.${n}: needs root") (lib.attrNames daemons);
    launchAgents = mapAttrs (_: localize) (
      mapAttrs (_: a: a.text) (filterAttrs (_: a: a.enable) config.environment.userLaunchAgents)
      // lib.mapAttrs' (_: a: {
        name = "${a.config.Label}.plist";
        value = lib.generators.toPlist { escape = true; } a.config;
      }) enabledHmAgents
    );
    defaults = mapAttrs (_: localize) {
      user =
        replaceStrings [ ''launchctl asuser "$(id -u -- ${user})" sudo --user=${user} -- '' ] [ "" ]
          config.system.activationScripts.userDefaults.text;
      system = config.system.activationScripts.defaults.text;
    };
    fonts = map (p: p.outPath) config.fonts.packages;
    brewfile = optionalString config.homebrew.enable config.homebrew.brewfile;
  };
}
