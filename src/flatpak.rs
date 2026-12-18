use std::collections::{BTreeMap, BTreeSet};

use crate::{
    core::{PackliftError, Result},
    system::{cancellation_requested, host_access_available, operation, Runner},
};

#[derive(Clone)]
pub struct UpdateGroup {
    pub scope: &'static str,
    pub origin: String,
    pub refs: Vec<String>,
    pub versions: BTreeMap<String, VersionChange>,
}

#[derive(Clone, Default)]
pub struct VersionChange {
    pub previous: String,
    pub target: String,
    pub name: String,
    pub commit: String,
}

pub struct PendingUpdates {
    pub groups: Vec<UpdateGroup>,
    pub failed_remotes: Vec<String>,
}

pub fn pending_updates(runner: &Runner) -> Result<PendingUpdates> {
    find_pending_updates(|args| runner.capture(args, false))
}

fn find_pending_updates(
    mut capture: impl FnMut(&[String]) -> Result<String>,
) -> Result<PendingUpdates> {
    let mut result = PendingUpdates {
        groups: Vec::new(),
        failed_remotes: Vec::new(),
    };
    let mut checked_scopes = 0;
    for scope in ["--user", "--system"] {
        let query =
            |verb: &str, columns: &str| ["flatpak", verb, scope, columns].map(str::to_owned);
        let installed = capture(&query(
            "list",
            "--columns=origin,ref,active:full,options,version,name",
        ));
        let (installed, enabled) = match installed {
            Ok(installed) if installed.trim().is_empty() => {
                checked_scopes += 1;
                continue;
            }
            Ok(installed) => match capture(&query("remotes", "--columns=name")) {
                Ok(enabled) => (installed, enabled),
                Err(error) => {
                    result.failed_remotes.push(format!("{scope}: {error}"));
                    continue;
                }
            },
            Err(error) => {
                result.failed_remotes.push(format!("{scope}: {error}"));
                continue;
            }
        };
        checked_scopes += 1;
        let enabled: BTreeSet<_> = enabled.lines().map(str::trim).collect();
        let mut metadata = BTreeMap::new();
        let mut origins = BTreeMap::<&str, BTreeMap<&str, (&str, &str)>>::new();
        for line in installed.lines() {
            let mut columns = line.splitn(6, '\t').map(str::trim);
            if let (Some(origin), Some(reference)) = (columns.next(), columns.next()) {
                if enabled.contains(origin) {
                    let active = columns.next().unwrap_or_default();
                    let alt_id = columns
                        .next()
                        .unwrap_or_default()
                        .split(',')
                        .find_map(|option| option.trim().strip_prefix("alt-id="))
                        .unwrap_or_default();
                    metadata.insert(
                        ref_without_kind(reference),
                        (
                            columns.next().unwrap_or_default(),
                            columns.next().unwrap_or_default(),
                        ),
                    );
                    origins
                        .entry(origin)
                        .or_default()
                        .insert(ref_without_kind(reference), (active, alt_id));
                }
            }
        }
        for (origin, refs) in origins {
            let args = [
                "flatpak",
                "remote-ls",
                scope,
                "--updates",
                "--columns=ref,commit,version",
                "--",
                origin,
            ]
            .map(str::to_owned);
            match capture(&args) {
                Ok(output) => {
                    let mut versions = BTreeMap::new();
                    let pending: BTreeSet<_> = output
                        .lines()
                        .filter_map(|line| {
                            let mut columns = line.split('\t').map(str::trim);
                            let reference = columns.next()?;
                            let (active, alt_id) = refs.get(ref_without_kind(reference))?;
                            if !reference.starts_with("app/") && !reference.starts_with("runtime/")
                            {
                                return None;
                            }
                            // Older Flatpak versions report current OCI refs as
                            // updates by comparing the image digest to the OSTree commit.
                            let remote = columns.next().unwrap_or_default();
                            if commit_matches(active, remote) || commit_matches(alt_id, remote) {
                                return None;
                            }
                            let (old, name) = metadata[ref_without_kind(reference)];
                            let new = columns.next().unwrap_or_default();
                            let display = |version: &str, commit: &str| {
                                if version.is_empty() || old == new {
                                    commit.chars().take(12).collect::<String>()
                                } else {
                                    version.to_owned()
                                }
                            };
                            versions.insert(
                                reference.to_owned(),
                                VersionChange {
                                    previous: display(old, active),
                                    target: display(new, remote),
                                    name: name.to_owned(),
                                    commit: remote.to_owned(),
                                },
                            );
                            Some(reference.to_owned())
                        })
                        .collect();
                    if !pending.is_empty() {
                        result.groups.push(UpdateGroup {
                            scope,
                            origin: origin.into(),
                            versions,
                            refs: pending.into_iter().collect(),
                        });
                    }
                }
                Err(_) => result.failed_remotes.push(format!("{scope}: {origin}")),
            }
        }
    }
    if checked_scopes == 0 {
        return Err(PackliftError::Message(result.failed_remotes.join("\n")));
    }
    Ok(result)
}

pub fn target_installed(list: &str, reference: &str, change: &VersionChange) -> bool {
    list.lines().any(|line| {
        let mut fields = line.split('\t').map(str::trim);
        let current = fields.next().unwrap_or_default();
        if ref_without_kind(current) != ref_without_kind(reference) {
            return false;
        }
        let commit = fields.next().unwrap_or_default();
        let version = fields.next().unwrap_or_default();
        let options = fields.next().unwrap_or_default();
        commit_matches(commit, &change.commit)
            || options
                .split(',')
                .filter_map(|option| option.trim().strip_prefix("alt-id="))
                .any(|alt| commit_matches(alt, &change.commit))
            || (!version.is_empty()
                && version == change.target
                && change.previous != change.target
                && change.commit.is_empty())
    })
}

fn commit_matches(local: &str, remote: &str) -> bool {
    // The CLI abbreviates the remote commit and the installed alt-id to
    // 12 hex digits, even with the full display width requested.
    let (short, long) = if local.len() <= remote.len() {
        (local, remote)
    } else {
        (remote, local)
    };
    short.len() >= 12
        && short.bytes().all(|byte| byte.is_ascii_hexdigit())
        && long.bytes().all(|byte| byte.is_ascii_hexdigit())
        && long.starts_with(short)
}

fn ref_without_kind(reference: &str) -> &str {
    reference
        .strip_prefix("app/")
        .or_else(|| reference.strip_prefix("runtime/"))
        .unwrap_or(reference)
}

pub fn install_updates(
    runner: &Runner,
    groups: &[UpdateGroup],
    noninteractive: bool,
) -> Result<()> {
    install_update_groups(groups, noninteractive, |group, args| {
        let stage = if group.scope == "--user" {
            "Updating Flatpaks for my account"
        } else {
            "Updating system Flatpaks"
        };
        runner.write(&flatpak_update_items_log(&group.refs));
        runner.write(&format!("{stage} ({})", group.origin));
        runner.run_flatpak_transaction(args).map(|_| ())
    })
}

fn flatpak_update_items_log(refs: &[String]) -> String {
    format!(
        "Flatpaks being updated: {}",
        refs.iter()
            .map(|reference| ref_without_kind(reference))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn install_update_groups(
    groups: &[UpdateGroup],
    noninteractive: bool,
    mut run: impl FnMut(&UpdateGroup, &[String]) -> Result<()>,
) -> Result<()> {
    let mut errors = Vec::new();
    for group in groups.iter().filter(|group| !group.refs.is_empty()) {
        if cancellation_requested() {
            return Err(PackliftError::Message("Operation canceled.".into()));
        }
        let mut args = ["flatpak", "update", group.scope, "--assumeyes"]
            .map(str::to_owned)
            .to_vec();
        if noninteractive {
            args.push("--noninteractive".into());
        }
        args.push("--".into());
        args.extend(group.refs.iter().cloned());
        if let Err(error) = run(group, &args) {
            if cancellation_requested() {
                return Err(error);
            }
            errors.push(format!("{} ({}): {error}", group.origin, group.scope));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(PackliftError::Message(errors.join("\n")))
    }
}

pub(crate) fn installation_flag(scope: &str) -> Option<String> {
    match scope {
        "user" => Some("--user".into()),
        "system" => Some("--system".into()),
        scope => scope
            .strip_prefix("system (")
            .and_then(|name| name.strip_suffix(')'))
            .filter(|name| !name.is_empty() && !name.contains(char::is_control))
            .map(|name| format!("--installation={name}")),
    }
}

#[derive(Clone, Copy)]
pub enum Access {
    Share,
    Socket,
    Device,
    Feature,
}

impl Access {
    pub fn enabled(self, permissions: &str, name: &str) -> bool {
        let key = match self {
            Self::Share => "shared",
            Self::Socket => "sockets",
            Self::Device => "devices",
            Self::Feature => "features",
        };
        permissions
            .lines()
            .skip_while(|line| *line != "[Context]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .is_some_and(|values| values.split(';').any(|value| value == name))
    }

    fn flag(self, enabled: bool) -> &'static str {
        match (self, enabled) {
            (Self::Share, true) => "share",
            (Self::Share, false) => "unshare",
            (Self::Socket, true) => "socket",
            (Self::Socket, false) => "nosocket",
            (Self::Device, true) => "device",
            (Self::Device, false) => "nodevice",
            (Self::Feature, true) => "allow",
            (Self::Feature, false) => "disallow",
        }
    }
}

pub fn filesystem_enabled(permissions: &str, path: &str) -> bool {
    permissions
        .lines()
        .skip_while(|line| *line != "[Context]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("filesystems=").map(str::to_owned))
        .and_then(|values| {
            values
                .split(';')
                .filter(|value| !value.is_empty())
                .filter_map(|value| {
                    if value == path
                        || value.split_once(':').is_some_and(|(location, mode)| {
                            location == path && matches!(mode, "ro" | "rw" | "create")
                        })
                    {
                        Some(true)
                    } else if value.strip_prefix('!') == Some(path) {
                        Some(false)
                    } else {
                        None
                    }
                })
                .next_back()
        })
        .unwrap_or(false)
}

pub enum FileAccess {
    ReadWrite,
    ReadOnly,
    Create,
    Deny,
}

pub enum BusAccess {
    Talk,
    Own,
    Deny,
}

pub enum Change {
    Toggle(Access, &'static str, bool),
    Filesystem(String, FileAccess),
    Bus {
        system: bool,
        name: String,
        level: BusAccess,
    },
    Environment {
        name: String,
        value: Option<String>,
    },
}

impl Change {
    fn argument(&self) -> Result<String> {
        let invalid = |message: &str| PackliftError::Message(message.into());
        Ok(match self {
            Self::Toggle(kind, name, enabled) => format!("--{}={name}", kind.flag(*enabled)),
            Self::Filesystem(path, access) => {
                if path.is_empty() || path.contains([':', ';']) || path.contains(char::is_control) {
                    return Err(invalid(
                        "Enter a Flatpak filesystem path without an access suffix.",
                    ));
                }
                match access {
                    FileAccess::ReadWrite => format!("--filesystem={path}"),
                    FileAccess::ReadOnly => format!("--filesystem={path}:ro"),
                    FileAccess::Create => format!("--filesystem={path}:create"),
                    FileAccess::Deny => format!("--nofilesystem={path}"),
                }
            }
            Self::Bus {
                system,
                name,
                level,
            } => {
                let service = name.strip_suffix(".*").unwrap_or(name);
                if !service.contains('.')
                    || !service
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                {
                    return Err(invalid(
                        "Enter a D-Bus service name such as org.example.Service.",
                    ));
                }
                let scope = if *system { "system-" } else { "" };
                let policy = match level {
                    BusAccess::Talk => "talk",
                    BusAccess::Own => "own",
                    BusAccess::Deny => "no-talk",
                };
                format!("--{scope}{policy}-name={name}")
            }
            Self::Environment { name, value } => {
                if name.is_empty()
                    || !name.bytes().enumerate().all(|(index, byte)| {
                        byte == b'_'
                            || byte.is_ascii_alphabetic()
                            || (index > 0 && byte.is_ascii_digit())
                    })
                    || value.as_ref().is_some_and(|value| value.contains('\0'))
                {
                    return Err(invalid("Enter a valid environment variable name."));
                }
                match value {
                    Some(value) => format!("--env={name}={value}"),
                    None => format!("--unset-env={name}"),
                }
            }
        })
    }
}

pub struct Permissions {
    pub effective: String,
    pub portal: Option<String>,
}

pub struct FlatpakTarget {
    pub reference: String,
    pub installation: String,
}

impl FlatpakTarget {
    fn app_id(&self) -> Result<&str> {
        let id = self.reference.split('/').next().unwrap_or_default();
        if !host_access_available() {
            return Err(PackliftError::HostAccessRequired);
        }
        if id.split('.').count() < 3
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(PackliftError::Message(
                "Invalid Flatpak application ID.".into(),
            ));
        }
        Ok(id)
    }

    pub fn permissions(&self, runner: &Runner) -> Result<Permissions> {
        let id = self.app_id()?;
        let installation = installation_flag(&self.installation)
            .ok_or_else(|| PackliftError::Message("Unknown Flatpak installation.".into()))?;
        let effective = runner.capture(
            &[
                "flatpak".into(),
                "info".into(),
                installation,
                "--show-permissions".into(),
                "--".into(),
                format!("app/{}", self.reference),
            ],
            false,
        )?;
        let portal = runner
            .capture(
                &[
                    "flatpak".into(),
                    "permission-show".into(),
                    "--".into(),
                    id.into(),
                ],
                false,
            )
            .ok();
        Ok(Permissions { effective, portal })
    }

    pub fn apply(&self, runner: &Runner, changes: &[Change]) -> Result<()> {
        let id = self.app_id()?;
        if changes.is_empty() {
            return Ok(());
        }
        let _operation = operation(&runner.data)?;
        let mut args = vec!["flatpak".into(), "override".into(), "--user".into()];
        for change in changes {
            args.push(change.argument()?);
        }
        args.extend(["--".into(), id.into()]);
        let private = args
            .iter()
            .any(|arg| arg.starts_with("--env="))
            .then_some("--env=");
        runner.capture_with_private_prefix(&args, false, private)?;
        Ok(())
    }

    pub fn reset(&self, runner: &Runner, portal: bool) -> Result<()> {
        let id = self.app_id()?;
        let _operation = operation(&runner.data)?;
        let mut args = if portal {
            vec!["flatpak".into(), "permission-reset".into()]
        } else {
            vec![
                "flatpak".into(),
                "override".into(),
                "--user".into(),
                "--reset".into(),
            ]
        };
        args.extend(["--".into(), id.into()]);
        runner.capture(&args, false)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_current_oci_images_falsely_reported_as_pending() {
        let pending = find_pending_updates(|args| {
            let words: Vec<_> = args.iter().map(String::as_str).collect();
            match words.as_slice() {
                ["flatpak", "list", "--user", ..] => Ok(String::new()),
                ["flatpak", "list", "--system", "--columns=origin,ref,active:full,options,version,name"] => Ok(concat!(
                    "fedora\torg.gnome.Calculator/x86_64/stable\t123456789abcdef0\tsystem,alt-id=a1b2c3d4e5f6,current\n",
                    "fedora\torg.fedoraproject.Platform/x86_64/f45\t123456789abcdef0\tsystem,alt-id=1234abcd5678\n",
                    "fedora\torg.gnome.Papers/x86_64/stable\t123456789abcdef0\tsystem,current\n",
                ).into()),
                ["flatpak", "remotes", "--system", "--columns=name"] => Ok("fedora\n".into()),
                ["flatpak", "remote-ls", "--system", "--updates", "--columns=ref,commit,version", "--", "fedora"] => Ok(concat!(
                    "app/org.gnome.Calculator/x86_64/stable\ta1b2c3d4e5f6\n",
                    "runtime/org.fedoraproject.Platform/x86_64/f45\t1234abcd5679\n",
                    "app/org.gnome.Papers/x86_64/stable\t123456789abc\n",
                ).into()),
                _ => panic!("unexpected query: {args:?}"),
            }
        }).unwrap();
        assert!(pending.failed_remotes.is_empty());
        assert_eq!(pending.groups.len(), 1);
        assert_eq!(
            pending.groups[0].refs,
            ["runtime/org.fedoraproject.Platform/x86_64/f45"]
        );
    }

    #[test]
    fn finds_updates_for_enabled_remotes_even_if_another_fails() {
        let broken = || Err(PackliftError::Message("unreachable".into()));
        let updates = find_pending_updates(|args| {
            let words: Vec<_> = args.iter().map(String::as_str).collect();
            match words.as_slice() {
                ["flatpak", "list", "--user", ..] => Ok(concat!(
                    "offline\torg.example.Offline/x86_64/stable\n",
                    "flathub\torg.example.User/x86_64/stable\t123456789abc\tuser\t1.2\tExample App\n",
                    "packlift-origin\torg.example.Bundle/x86_64/stable\n",
                ).into()),
                ["flatpak", "list", "--system", ..] => Ok("flathub\torg.example.System/x86_64/24.08\n".into()),
                ["flatpak", "remotes", "--user", "--columns=name"] => Ok("offline\nflathub\n".into()),
                ["flatpak", "remotes", "--system", "--columns=name"] => Ok("flathub\n".into()),
                ["flatpak", "remote-ls", "--user", "--updates", "--columns=ref,commit,version", "--", "offline"] => broken(),
                ["flatpak", "remote-ls", "--user", "--updates", "--columns=ref,commit,version", "--", "flathub"] => Ok(concat!(
                    "app/org.example.User/x86_64/stable\tabcdef012345\t1.3\n",
                    "app/org.example.Unrelated/x86_64/stable\n",
                ).into()),
                ["flatpak", "remote-ls", "--system", "--updates", "--columns=ref,commit,version", "--", "flathub"] => Ok("runtime/org.example.System/x86_64/24.08\n".into()),
                _ => panic!("unexpected query: {args:?}"),
            }
        }).unwrap();
        assert_eq!(updates.failed_remotes, ["--user: offline"]);
        assert_eq!(updates.groups.len(), 2);
        let change = &updates.groups[0].versions["app/org.example.User/x86_64/stable"];
        assert_eq!(change.name, "Example App");
        assert_eq!(change.previous, "1.2");
        assert_eq!(change.target, "1.3");
        let reference = &updates.groups[0].refs[0];
        assert!(target_installed(
            "org.example.User/x86_64/stable\tabcdef0123456789\t1.3",
            reference,
            change
        ));
        assert!(!target_installed(
            "org.example.User/x86_64/stable\t123456789abc\t1.2",
            reference,
            change
        ));
        assert_eq!(updates.groups[0].scope, "--user");
        assert_eq!(
            updates.groups[0].refs,
            ["app/org.example.User/x86_64/stable"]
        );
        assert_eq!(updates.groups[1].scope, "--system");
        assert_eq!(
            updates.groups[1].refs,
            ["runtime/org.example.System/x86_64/24.08"]
        );
    }

    #[test]
    fn update_operation_log_lists_every_flatpak_without_repeating_ref_kind() {
        let refs = vec![
            "app/org.example.Editor/x86_64/stable".to_owned(),
            "runtime/org.example.Platform/x86_64/stable".to_owned(),
        ];
        assert_eq!(
            flatpak_update_items_log(&refs),
            "Flatpaks being updated: org.example.Editor/x86_64/stable, org.example.Platform/x86_64/stable"
        );
    }

    #[test]
    fn failed_flatpak_transaction_does_not_block_other_update_groups() {
        let group = |scope, origin: &str, reference: &str| UpdateGroup {
            scope,
            origin: origin.into(),
            refs: vec![reference.into()],
            versions: BTreeMap::new(),
        };
        let groups = [
            group("--user", "broken", "app/org.example.Broken/x86_64/stable"),
            group("--user", "flathub", "app/org.example.Works/x86_64/stable"),
            group(
                "--system",
                "fedora",
                "runtime/org.example.Platform/x86_64/f45",
            ),
        ];
        let mut attempts = Vec::new();
        let error = install_update_groups(&groups, true, |group, args| {
            attempts.push(args.to_vec());
            if group.origin == "broken" {
                Err(PackliftError::Message("Download failed".into()))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(error.to_string().contains("broken"));
        assert_eq!(attempts.len(), 3);
        assert_eq!(
            attempts[1],
            [
                "flatpak",
                "update",
                "--user",
                "--assumeyes",
                "--noninteractive",
                "--",
                "app/org.example.Works/x86_64/stable"
            ]
        );
        assert_eq!(
            attempts[2],
            [
                "flatpak",
                "update",
                "--system",
                "--assumeyes",
                "--noninteractive",
                "--",
                "runtime/org.example.Platform/x86_64/f45"
            ]
        );
        install_update_groups(&groups[1..2], false, |_, args| {
            assert!(!args.iter().any(|arg| arg == "--noninteractive"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn edits_use_specific_flatpak_override_flags() {
        assert_eq!(
            Change::Toggle(Access::Socket, "x11", false)
                .argument()
                .unwrap(),
            "--nosocket=x11"
        );
        assert_eq!(
            Change::Filesystem("~/My Games".into(), FileAccess::ReadOnly)
                .argument()
                .unwrap(),
            "--filesystem=~/My Games:ro"
        );
        assert_eq!(
            Change::Bus {
                system: true,
                name: "org.example.Service".into(),
                level: BusAccess::Deny
            }
            .argument()
            .unwrap(),
            "--system-no-talk-name=org.example.Service"
        );
        assert_eq!(
            Change::Environment {
                name: "MY_VAR".into(),
                value: Some("a=b".into())
            }
            .argument()
            .unwrap(),
            "--env=MY_VAR=a=b"
        );
        assert!(Change::Environment {
            name: "X=Y".into(),
            value: None
        }
        .argument()
        .is_err());
        assert!(Change::Filesystem("home:ro".into(), FileAccess::ReadOnly)
            .argument()
            .is_err());
        assert_eq!(
            installation_flag("system (games)").as_deref(),
            Some("--installation=games")
        );
    }

    #[test]
    fn active_toggles_ignore_denials_and_other_sections() {
        let input = "[Context]\nshared=network;\nsockets=!x11;wayland;\n[Other]\nsockets=x11;\n";
        assert!(Access::Share.enabled(input, "network"));
        assert!(Access::Socket.enabled(input, "wayland"));
        assert!(!Access::Socket.enabled(input, "x11"));
        assert!(!Access::Device.enabled(input, "dri"));
    }

    #[test]
    fn filesystem_switches_read_explicit_allow_and_deny_rules() {
        let permissions =
            "[Context]\nfilesystems=home:ro;xdg-download;!xdg-download;host;\n[Other]\nfilesystems=!home;\n";
        assert!(filesystem_enabled(permissions, "home"));
        assert!(!filesystem_enabled(permissions, "xdg-download"));
        assert!(filesystem_enabled(permissions, "host"));
        assert!(!filesystem_enabled(permissions, "xdg-pictures"));
    }
}
