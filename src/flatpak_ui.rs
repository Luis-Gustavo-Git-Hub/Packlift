use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
};

use adw::prelude::*;
use packlift::{
    core::Result,
    flatpak::{
        filesystem_enabled, Access, BusAccess, Change, FileAccess, FlatpakTarget, Permissions,
    },
    system::Runner,
};
use serde_json::Value;

use crate::{home_label, i18n::tr, text_button};

struct PermissionSwitch {
    kind: Access,
    key: &'static str,
    row: adw::SwitchRow,
}

impl PermissionSwitch {
    fn load(&self, permissions: &str) {
        self.row
            .set_active(self.kind.enabled(permissions, self.key));
    }
}

struct FilesystemSwitch {
    key: &'static str,
    row: adw::SwitchRow,
}

impl FilesystemSwitch {
    fn load(&self, permissions: &str) {
        self.row
            .set_active(filesystem_enabled(permissions, self.key));
    }
}

fn permission_columns() -> (gtk::FlowBox, [gtk::Box; 2]) {
    let layout = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(1)
        .max_children_per_line(2)
        .column_spacing(16)
        .row_spacing(16)
        .build();
    let widths = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    let columns = std::array::from_fn(|_| {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 16);
        column.set_width_request(300);
        column.set_valign(gtk::Align::Start);
        column.set_hexpand(true);
        widths.add_widget(&column);
        let child = gtk::FlowBoxChild::new();
        child.set_focusable(false);
        child.set_child(Some(&column));
        layout.append(&child);
        column
    });
    (layout, columns)
}

pub(super) fn editor(window: &adw::ApplicationWindow, record: &Value) -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let status = home_label(tr("Loading permissions…"), "dim-label");
    status.set_selectable(true);
    panel.append(&status);

    let Some(reference) = record["target"].as_str() else {
        set_status(&status, tr("Could not load permissions."), true);
        return panel;
    };
    let target = Arc::new(FlatpakTarget {
        reference: reference.into(),
        installation: record["flatpak_scope"].as_str().unwrap_or("user").into(),
    });
    let retry = text_button(tr("Try again"));
    retry.set_halign(gtk::Align::Start);
    retry.set_visible(false);
    panel.append(&retry);

    let controls = gtk::Box::new(gtk::Orientation::Vertical, 16);
    controls.set_visible(false);
    panel.append(&controls);
    let (layout, [left, right]) = permission_columns();
    controls.append(&layout);
    let mut switches = Vec::new();
    for (column, title, entries) in [
        (
            &left,
            "Network and display",
            &[
                (Access::Share, "network", "Network access"),
                (Access::Share, "ipc", "Shared memory (IPC)"),
                (Access::Socket, "wayland", "Wayland"),
                (Access::Socket, "x11", "X11"),
                (Access::Socket, "fallback-x11", "Fallback X11"),
            ][..],
        ),
        (
            &right,
            "Audio and devices",
            &[
                (Access::Socket, "pulseaudio", "Audio"),
                (Access::Device, "dri", "Graphics acceleration"),
                (Access::Device, "input", "Input devices"),
                (Access::Device, "usb", "USB devices"),
                (Access::Device, "all", "All devices"),
                (Access::Device, "kvm", "Virtualization (KVM)"),
                (Access::Device, "shm", "Shared memory device"),
            ][..],
        ),
        (
            &left,
            "System services",
            &[
                (Access::Socket, "cups", "Printing"),
                (Access::Socket, "ssh-auth", "SSH agent"),
                (Access::Socket, "gpg-agent", "GPG agent"),
                (Access::Socket, "gpg-agent-extra", "GPG agent extra socket"),
                (
                    Access::Socket,
                    "gpg-agent-browser",
                    "GPG agent browser socket",
                ),
                (Access::Socket, "gpg-agent-ssh", "GPG agent SSH socket"),
                (Access::Socket, "pcsc", "Smart cards"),
                (Access::Socket, "session-bus", "Unrestricted session bus"),
                (Access::Socket, "system-bus", "Unrestricted system bus"),
                (Access::Feature, "bluetooth", "Bluetooth"),
                (Access::Feature, "devel", "Development tools"),
                (
                    Access::Feature,
                    "multiarch",
                    "Programs from other architectures",
                ),
                (
                    Access::Feature,
                    "per-app-dev-shm",
                    "Application shared memory",
                ),
                (Access::Feature, "canbus", "Controller Area Network bus"),
            ][..],
        ),
    ] {
        let group = adw::PreferencesGroup::builder().title(tr(title)).build();
        for &(kind, key, label) in entries {
            let row = adw::SwitchRow::builder().title(tr(label)).build();
            let switch = PermissionSwitch { kind, key, row };
            group.add(&switch.row);
            switches.push(switch);
        }
        column.append(&group);
    }

    let filesystem_group = adw::PreferencesGroup::builder()
        .title(tr("Files and folders"))
        .description(tr("Common filesystem access granted to this app."))
        .build();
    let filesystem_switches = [
        ("home", "Home folder"),
        ("host", "All system files"),
        ("xdg-download", "Downloads"),
        ("xdg-documents", "Documents"),
        ("xdg-pictures", "Pictures"),
        ("xdg-videos", "Videos"),
        ("xdg-music", "Music"),
        ("xdg-desktop", "Desktop"),
        ("xdg-public-share", "Public share"),
    ]
    .into_iter()
    .map(|(key, label)| {
        let row = adw::SwitchRow::builder().title(tr(label)).build();
        let switch = FilesystemSwitch { key, row };
        filesystem_group.add(&switch.row);
        switch
    })
    .collect::<Vec<_>>();
    right.append(&filesystem_group);
    let filesystem_switches = Rc::new(filesystem_switches);

    let extra = adw::PreferencesGroup::new();
    let advanced = rule_group(&extra, tr("Advanced"));
    let rules = adw::PreferencesGroup::builder()
        .title(tr("Custom rules"))
        .build();
    rules.set_margin_top(8);
    rules.set_margin_bottom(8);
    rules.set_margin_start(12);
    rules.set_margin_end(12);
    advanced.add_row(&rules);
    let filesystem = rule_group(&rules, tr("Files and folders"));
    let location = choice(
        &filesystem,
        tr("Location"),
        &[
            tr("Custom path"),
            tr("Home folder"),
            tr("Host files"),
            tr("Downloads"),
        ],
    );
    let path = entry(&filesystem, tr("Path"), "/mnt/Games");
    let location_path = path.clone();
    location.connect_selected_notify(move |choice| {
        let preset = ["", "home", "host", "xdg-download"][choice.selected().min(3) as usize];
        location_path.set_text(preset);
        location_path.set_editable(preset.is_empty());
    });
    let file_modes = choice(
        &filesystem,
        tr("File access"),
        &[
            tr("Read and write"),
            tr("Read only"),
            tr("Create if missing"),
            tr("Block"),
        ],
    );

    let bus = rule_group(&rules, tr("D-Bus services"));
    let service = entry(&bus, tr("Service name"), "org.example.Service");
    let bus_scope = choice(&bus, tr("Bus"), &[tr("Session bus"), tr("System bus")]);
    let bus_modes = choice(
        &bus,
        tr("Service access"),
        &[tr("Talk"), tr("Own name"), tr("Block")],
    );

    let environment = rule_group(&rules, tr("Environment variables"));
    let variable = entry(&environment, tr("Variable name"), "EXAMPLE_VAR");
    let value = entry(&environment, tr("Value"), "");
    let env_modes = choice(
        &environment,
        tr("Variable action"),
        &[tr("Set value"), tr("Unset variable")],
    );
    let value_entry = value.clone();
    env_modes.connect_selected_notify(move |mode| value_entry.set_sensitive(mode.selected() == 0));
    let reports = rule_group(&extra, tr("Details"));
    let effective_group = adw::PreferencesGroup::builder()
        .title(tr("Effective permissions"))
        .build();
    let effective = report(&effective_group);
    let portal_group = adw::PreferencesGroup::builder()
        .title(tr("Portal permissions"))
        .description(tr(
            "These permissions were granted through desktop prompts.",
        ))
        .build();
    let portal = report(&portal_group);
    let reset_portal = text_button(tr("Reset portal permissions…"));
    reset_portal.set_halign(gtk::Align::Start);
    reset_portal.set_margin_top(10);
    portal_group.add(&reset_portal);
    let report_content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    report_content.set_margin_top(8);
    report_content.set_margin_bottom(8);
    report_content.set_margin_start(12);
    report_content.set_margin_end(12);
    report_content.append(&effective_group);
    report_content.append(&portal_group);
    reports.add_row(&report_content);
    controls.append(&extra);

    controls.append(&home_label(
        tr("Changes apply to all installations of this app for your account. Restart the app to apply them."),
        "dim-label",
    ));
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let reset = text_button(tr("Restore defaults…"));
    actions.append(&reset);
    controls.prepend(&actions);

    let switches = Rc::new(switches);
    let update = {
        let switches = switches.clone();
        let filesystem_switches = filesystem_switches.clone();
        let reset_portal = reset_portal.downgrade();
        move |permissions: Permissions| {
            for switch in &*switches {
                switch.load(&permissions.effective);
            }
            for switch in filesystem_switches.iter() {
                switch.load(&permissions.effective);
            }
            effective.set_text(if permissions.effective.trim().is_empty() {
                tr("No permissions reported.")
            } else {
                permissions.effective.trim()
            });
            if let Some(reset_portal) = reset_portal.upgrade() {
                reset_portal.set_sensitive(
                    permissions
                        .portal
                        .as_ref()
                        .is_some_and(|text| !text.trim().is_empty()),
                );
            }
            portal.set_text(match permissions.portal.as_deref().map(str::trim) {
                Some("") => tr("No portal permissions saved."),
                Some(text) => text,
                None => tr("The desktop permission store is unavailable."),
            });
        }
    };
    let editor = Rc::new(Editor {
        target,
        controls: controls.downgrade(),
        status: status.downgrade(),
        retry: retry.downgrade(),
        update: Box::new(update),
        busy: Cell::new(false),
        syncing: Cell::new(false),
        pending: RefCell::new(VecDeque::new()),
        failure: RefCell::new(None),
    });
    let start = editor.clone();
    panel.connect_map(move |_| {
        if let Some(controls) = start.controls.upgrade() {
            if !controls.is_visible() && !start.retry.upgrade().is_some_and(|row| row.is_visible())
            {
                start.run(Action::Load);
            }
        }
    });
    let reload = editor.clone();
    retry.connect_clicked(move |_| reload.run(Action::Load));

    for switch in &*switches {
        let (kind, key) = (switch.kind, switch.key);
        autosave_switch(&switch.row, &editor, move |active| {
            Change::Toggle(kind, key, active)
        });
    }
    for switch in &*filesystem_switches {
        let key = switch.key;
        autosave_switch(&switch.row, &editor, move |active| {
            Change::Filesystem(
                key.into(),
                if active {
                    FileAccess::ReadWrite
                } else {
                    FileAccess::Deny
                },
            )
        });
    }
    add_rule(&filesystem, &editor, move || {
        let mode = match file_modes.selected() {
            1 => FileAccess::ReadOnly,
            2 => FileAccess::Create,
            3 => FileAccess::Deny,
            _ => FileAccess::ReadWrite,
        };
        Change::Filesystem(path.text().trim().into(), mode)
    });
    add_rule(&bus, &editor, move || {
        let level = match bus_modes.selected() {
            1 => BusAccess::Own,
            2 => BusAccess::Deny,
            _ => BusAccess::Talk,
        };
        Change::Bus {
            system: bus_scope.selected() == 1,
            name: service.text().trim().into(),
            level,
        }
    });
    add_rule(&environment, &editor, move || Change::Environment {
        name: variable.text().trim().into(),
        value: (env_modes.selected() == 0).then(|| value.text().into()),
    });

    for (button, portal_only, question, detail) in [
        (
            reset,
            false,
            tr("Restore default permissions?"),
            tr("Remove all custom sandbox rules for this app from your account."),
        ),
        (
            reset_portal,
            true,
            tr("Reset portal permissions?"),
            tr("The app may ask again for permissions granted through desktop prompts."),
        ),
    ] {
        let parent = window.downgrade();
        let panel = panel.downgrade();
        let editor = editor.clone();
        button.connect_clicked(move |_| {
            let Some(parent) = parent.upgrade() else {
                return;
            };
            let dialog = adw::MessageDialog::new(Some(&parent), Some(question), Some(detail));
            dialog.add_response("cancel", tr("Cancel"));
            dialog.add_response("reset", tr("Reset"));
            dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let editor = editor.clone();
            let panel = panel.clone();
            dialog.connect_response(Some("reset"), move |_, _| {
                if panel.upgrade().is_some_and(|panel| panel.is_mapped()) {
                    editor.run(Action::Reset { portal_only });
                }
            });
            dialog.present();
        });
    }
    panel
}

enum Action {
    Load,
    Save(Change),
    Reset { portal_only: bool },
}

struct Editor {
    target: Arc<FlatpakTarget>,
    controls: glib::WeakRef<gtk::Box>,
    status: glib::WeakRef<gtk::Label>,
    retry: glib::WeakRef<gtk::Button>,
    update: Box<dyn Fn(Permissions)>,
    busy: Cell<bool>,
    syncing: Cell<bool>,
    pending: RefCell<VecDeque<Action>>,
    failure: RefCell<Option<String>>,
}

impl Editor {
    fn run(self: &Rc<Self>, action: Action) {
        if self.busy.replace(true) {
            if !matches!(action, Action::Load) {
                self.pending.borrow_mut().push_back(action);
            }
            return;
        }
        let saving = matches!(action, Action::Save(_));
        let (pending, done) = match &action {
            Action::Load => (tr("Loading permissions…"), ""),
            Action::Save(_) => (
                tr("Saving permissions…"),
                tr("Permissions saved. Restart the app to apply them."),
            ),
            Action::Reset { .. } => (tr("Working…"), tr("Permissions reset.")),
        };
        if let Some(controls) = self.controls.upgrade() {
            controls.set_sensitive(saving);
        }
        if let Some(retry) = self.retry.upgrade() {
            retry.set_visible(false);
        }
        if let Some(status) = self.status.upgrade() {
            status.set_visible(true);
            set_status(&status, pending, false);
        }
        let editor = self.clone();
        let target = self.target.clone();
        let hold = gio::Application::default().map(|app| app.hold());
        glib::MainContext::default().spawn_local(async move {
            let _hold = hold;
            let result = gio::spawn_blocking(move || -> Result<_> {
                let runner = Runner::new(None, Arc::new(|_| {}))?;
                let applied = match action {
                    Action::Load => Ok(()),
                    Action::Save(change) => target.apply(&runner, &[change]),
                    Action::Reset { portal_only } => target.reset(&runner, portal_only),
                };
                Ok((applied, target.permissions(&runner)))
            })
            .await;
            let permissions = match result {
                Ok(Ok((applied, permissions))) => {
                    if let Err(error) = applied {
                        editor.failure.replace(Some(error.to_string()));
                    }
                    permissions.map_err(|error| error.to_string())
                }
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err(tr("The operation ended unexpectedly.").to_owned()),
            };
            editor.busy.set(false);
            let next = editor.pending.borrow_mut().pop_front();
            if let Some(next) = next {
                if let Err(error) = permissions {
                    editor.failure.replace(Some(error));
                }
                editor.run(next);
                return;
            }
            let failure = editor.failure.take();
            let (Some(controls), Some(status), Some(retry)) = (
                editor.controls.upgrade(),
                editor.status.upgrade(),
                editor.retry.upgrade(),
            ) else {
                return;
            };
            match permissions {
                Ok(permissions) => {
                    editor.syncing.set(true);
                    (editor.update)(permissions);
                    editor.syncing.set(false);
                    controls.set_sensitive(true);
                    controls.set_visible(true);
                    status.set_visible(failure.is_some() || !done.is_empty());
                    if let Some(error) = failure {
                        set_status(&status, &error, true);
                    } else if !done.is_empty() {
                        set_status(&status, done, false);
                    }
                }
                Err(error) => {
                    controls.set_sensitive(false);
                    set_status(&status, failure.as_deref().unwrap_or(&error), true);
                    retry.set_visible(true);
                }
            }
        });
    }
}

fn autosave_switch(
    row: &adw::SwitchRow,
    editor: &Rc<Editor>,
    change: impl Fn(bool) -> Change + 'static,
) {
    let editor = Rc::downgrade(editor);
    row.connect_active_notify(move |row| {
        if let Some(editor) = editor.upgrade().filter(|editor| !editor.syncing.get()) {
            editor.run(Action::Save(change(row.is_active())));
        }
    });
}

fn add_rule(row: &adw::ExpanderRow, editor: &Rc<Editor>, change: impl Fn() -> Change + 'static) {
    let button = text_button(tr("Add rule"));
    button.set_halign(gtk::Align::End);
    let editor = Rc::downgrade(editor);
    button.connect_clicked(move |_| {
        if let Some(editor) = editor.upgrade() {
            editor.run(Action::Save(change()));
        }
    });
    row.add_row(&button);
}

fn rule_group(group: &adw::PreferencesGroup, title: &str) -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder().title(title).build();
    group.add(&row);
    row
}

fn entry(row: &adw::ExpanderRow, title: &str, hint: &str) -> gtk::Entry {
    let line = adw::ActionRow::builder().title(title).build();
    let field = gtk::Entry::builder()
        .placeholder_text(hint)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    field.update_property(&[gtk::accessible::Property::Label(title)]);
    line.add_suffix(&field);
    row.add_row(&line);
    field
}

fn choice(row: &adw::ExpanderRow, title: &str, options: &[&str]) -> adw::ComboRow {
    let choice = adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(options))
        .build();
    row.add_row(&choice);
    choice
}

fn report(group: &adw::PreferencesGroup) -> gtk::Label {
    let label = home_label("", "monospace");
    label.set_selectable(true);
    label.set_margin_start(12);
    label.set_margin_end(12);
    label.set_margin_top(10);
    label.set_margin_bottom(10);
    let frame = gtk::Frame::builder().child(&label).build();
    frame.add_css_class("card");
    group.add(&frame);
    label
}

fn set_status(label: &gtk::Label, message: &str, error: bool) {
    label.set_text(message);
    if error {
        label.add_css_class("error");
    } else {
        label.remove_css_class("error");
    }
    label.announce(message, gtk::AccessibleAnnouncementPriority::Medium);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_columns_wrap_without_recreating_the_switches() {
        crate::with_gtk_test(|| {
            let (layout, [left, right]) = permission_columns();
            let toggle = adw::SwitchRow::builder()
                .title("Network access")
                .active(true)
                .build();
            left.append(&toggle);
            right.append(
                &adw::SwitchRow::builder()
                    .title("Programs from other architectures")
                    .build(),
            );
            let first = layout.child_at_index(0).unwrap();
            let second = layout.child_at_index(1).unwrap();
            for width in [960, 460, 960] {
                let height = layout.measure(gtk::Orientation::Vertical, width).1;
                layout.allocate(width, height, -1, None);
                assert_eq!(
                    first.allocation().y() == second.allocation().y(),
                    width == 960
                );
                assert!(toggle.is_active());
            }
        });
    }

    #[test]
    fn permissions_editor_keeps_restore_defaults_without_a_save_button() {
        crate::with_gtk_test(|| {
            let window = adw::ApplicationWindow::builder().build();
            let panel = editor(
                &window,
                &serde_json::json!({"target": "org.example.App/x86_64/stable"}),
            );
            let controls = panel.last_child().unwrap().downcast::<gtk::Box>().unwrap();
            let actions = controls
                .first_child()
                .unwrap()
                .downcast::<gtk::Box>()
                .unwrap();
            let reset = actions
                .first_child()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap();
            assert_eq!(reset.label().as_deref(), Some(tr("Restore defaults…")));
            assert!(reset.next_sibling().is_none());
            let columns = actions
                .next_sibling()
                .and_downcast::<gtk::FlowBox>()
                .unwrap();
            for index in 0..2 {
                let column = columns.child_at_index(index).unwrap().child().unwrap();
                let group = column.first_child().unwrap();
                assert!(group.is::<adw::PreferencesGroup>());
                assert!(group.next_sibling().unwrap().is::<adw::PreferencesGroup>());
            }
        });
    }

    #[test]
    fn toggles_queue_user_changes_without_saving_the_loaded_values() {
        crate::with_gtk_test(|| {
            let editor = Rc::new(Editor {
                target: Arc::new(FlatpakTarget {
                    reference: String::new(),
                    installation: String::new(),
                }),
                controls: glib::WeakRef::new(),
                status: glib::WeakRef::new(),
                retry: glib::WeakRef::new(),
                update: Box::new(|_| {}),
                busy: Cell::new(true),
                syncing: Cell::new(true),
                pending: RefCell::default(),
                failure: RefCell::default(),
            });
            let switch = FilesystemSwitch {
                key: "xdg-download",
                row: adw::SwitchRow::new(),
            };
            autosave_switch(&switch.row, &editor, |active| {
                Change::Toggle(Access::Share, "network", active)
            });
            switch.load("[Context]\nfilesystems=xdg-download;\n");
            assert!(switch.row.is_active());
            assert!(editor.pending.borrow().is_empty());
            editor.syncing.set(false);
            switch.row.set_active(false);
            switch.row.set_active(true);
            let mut pending = editor.pending.borrow_mut();
            assert!(matches!(
                pending.pop_front(),
                Some(Action::Save(Change::Toggle(_, "network", false)))
            ));
            assert!(matches!(
                pending.pop_front(),
                Some(Action::Save(Change::Toggle(_, "network", true)))
            ));
            assert!(pending.is_empty());
        });
    }
}
