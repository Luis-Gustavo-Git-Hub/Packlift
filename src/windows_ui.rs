use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
};

use adw::prelude::*;
use packlift::{
    core::PackliftError,
    installer::{windows_options_for_record, DllOverride, WindowsLaunchOptions, WindowsOptions},
};
use serde_json::Value;

use crate::{home_label, i18n::tr, installer, text_button};

struct SearchGroup {
    widget: gtk::Widget,
    title: String,
    page: String,
    rows: Vec<(gtk::Widget, String, bool)>,
}

struct SwitchSettings<'a> {
    groups: &'a Rc<RefCell<Vec<SearchGroup>>>,
    group_index: usize,
    inherited_default: bool,
    advanced: bool,
    status: &'a gtk::Label,
    dirty: &'a Rc<Cell<bool>>,
}

impl<'a> SwitchSettings<'a> {
    fn new(
        groups: &'a Rc<RefCell<Vec<SearchGroup>>>,
        group_index: usize,
        inherited_default: bool,
        advanced: bool,
        status: &'a gtk::Label,
        dirty: &'a Rc<Cell<bool>>,
    ) -> Self {
        Self {
            groups,
            group_index,
            inherited_default,
            advanced,
            status,
            dirty,
        }
    }
}

pub(super) fn default_windows_options_settings(
    window: &adw::ApplicationWindow,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(tr("Default Windows options"))
        .description(tr(
            "Defaults apply to Windows apps unless an app has its own setting.",
        ))
        .build();
    let row = adw::ActionRow::builder()
        .title(tr("Windows system defaults"))
        .subtitle(tr(
            "Choose which system options inherited Windows apps use.",
        ))
        .build();
    let configure = text_button(tr("Configure…"));
    configure.set_valign(gtk::Align::Center);
    row.add_suffix(&configure);
    group.add(&row);
    let owner = window.downgrade();
    configure.connect_clicked(move |_| {
        if let Some(window) = owner.upgrade() {
            open_global_options_window(&window);
        }
    });
    group
}

fn open_global_options_window(parent: &adw::ApplicationWindow) {
    let initial = installer()
        .map(|manager| manager.windows_global_options())
        .unwrap_or_default();
    let dialog = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(tr("Default Windows options"))
        .default_width(640)
        .default_height(680)
        .resizable(true)
        .build();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(
        tr("Default Windows options"),
        "",
    )));
    let cancel = text_button(tr("Cancel"));
    let reset = text_button(tr("Reset"));
    let save = text_button(tr("Save"));
    save.add_css_class("suggested-action");
    header.pack_start(&cancel);
    header.pack_end(&save);
    header.pack_end(&reset);
    toolbar.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    let note = home_label(
        tr("Apps with a custom value keep it. Set MangoHud or GameMode here to apply that default to inherited Windows apps."),
        "dim-label",
    );
    note.set_wrap(true);
    content.append(&note);

    let system_group = adw::PreferencesGroup::builder()
        .title(tr("System options"))
        .build();
    let mango = global_switch_row(
        &system_group,
        "FPS counter (MangoHud)",
        initial.system.mango_hud.unwrap_or(false),
    );
    let game_mode = global_switch_row(
        &system_group,
        "Enable GameMode",
        initial.system.game_mode.unwrap_or(false),
    );
    content.append(&system_group);

    let status = gtk::Label::new(Some(tr("Settings are ready.")));
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status.add_css_class("dim-label");
    content.append(&status);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&content)
        .build();
    toolbar.set_content(Some(&scroll));
    dialog.set_content(Some(&toolbar));

    let rows = [mango.downgrade(), game_mode.downgrade()];
    let resetting = Rc::new(Cell::new(false));
    let reset_to_defaults = Rc::new(Cell::new(false));
    save.set_sensitive(false);
    for row in [&mango, &game_mode] {
        let resetting = resetting.clone();
        let reset_to_defaults = reset_to_defaults.clone();
        let save = save.downgrade();
        let status = status.downgrade();
        row.connect_active_notify(move |_| {
            if resetting.get() {
                return;
            }
            reset_to_defaults.set(false);
            if let Some(save) = save.upgrade() {
                save.set_sensitive(true);
            }
            if let Some(status) = status.upgrade() {
                status.set_text(tr("Unsaved changes"));
            }
        });
    }

    reset.connect_clicked({
        let rows = rows.clone();
        let resetting = resetting.clone();
        let reset_to_defaults = reset_to_defaults.clone();
        let save = save.downgrade();
        let status = status.downgrade();
        move |_| {
            resetting.set(true);
            for row in &rows {
                if let Some(row) = row.upgrade() {
                    row.set_active(false);
                }
            }
            resetting.set(false);
            reset_to_defaults.set(true);
            if let Some(save) = save.upgrade() {
                save.set_sensitive(true);
            }
            if let Some(status) = status.upgrade() {
                status.set_text(tr("Built-in defaults selected. Save to apply them."));
            }
        }
    });

    let dialog_for_save = dialog.downgrade();
    let status_for_save = status.downgrade();
    let save_for_save = save.downgrade();
    let initial_for_save = initial.clone();
    let reset_for_save = reset_to_defaults.clone();
    save.connect_clicked(move |button| {
        let values = rows
            .iter()
            .map(|row| row.upgrade().map(|row| row.is_active()))
            .collect::<Option<Vec<_>>>();
        let Some(values) = values else {
            return;
        };
        let options = if reset_for_save.get() {
            WindowsOptions::default()
        } else {
            let mut options = initial_for_save.clone();
            options.system.mango_hud = Some(values[0]);
            options.system.game_mode = Some(values[1]);
            options
        };
        button.set_sensitive(false);
        if let Some(status) = status_for_save.upgrade() {
            status.set_text(tr("Saving Windows defaults…"));
            status.remove_css_class("error");
        }
        let dialog = dialog_for_save.clone();
        let button = save_for_save.clone();
        let status = status_for_save.clone();
        glib::MainContext::default().spawn_local(async move {
            let result =
                gio::spawn_blocking(move || installer()?.save_windows_global_options(&options))
                    .await
                    .unwrap_or_else(|_| {
                        Err(PackliftError::Message(
                            tr("The operation ended unexpectedly.").into(),
                        ))
                    });
            match result {
                Ok(()) => {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.close();
                    }
                }
                Err(error) => {
                    if let Some(status) = status.upgrade() {
                        status.set_text(&error.to_string());
                        status.add_css_class("error");
                    }
                    if let Some(button) = button.upgrade() {
                        button.set_sensitive(true);
                    }
                }
            }
        });
    });
    cancel.connect_clicked({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    dialog.present();
}

fn global_switch_row(
    group: &adw::PreferencesGroup,
    title: &'static str,
    active: bool,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(tr(title))
        .active(active)
        .build();
    row.update_property(&[gtk::accessible::Property::Label(tr(title))]);
    group.add(&row);
    row
}

pub(super) fn launch_settings(
    window: &adw::ApplicationWindow,
    record: &Value,
    saved: impl Fn(Value) + 'static,
) -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    if record["id"].as_str().is_none() {
        return panel;
    }
    let group = adw::PreferencesGroup::builder()
        .title(tr("Windows launch options"))
        .description(tr(
            "These settings also apply to the shortcut in your app menu.",
        ))
        .build();
    let row = adw::ActionRow::builder()
        .title(tr("Configure Windows options"))
        .subtitle(runtime_summary(record))
        .title_lines(2)
        .subtitle_lines(3)
        .build();
    let configure = text_button(tr("Configure…"));
    configure.add_css_class("suggested-action");
    configure.set_valign(gtk::Align::Center);
    row.add_suffix(&configure);
    group.add(&row);
    panel.append(&group);

    let current = Rc::new(RefCell::new(record.clone()));
    let saved = Rc::new(saved);
    let saved_row = row.downgrade();
    let current_saved = current.clone();
    let saved_callback = saved.clone();
    let save_and_refresh: Rc<dyn Fn(Value)> = Rc::new(move |record| {
        *current_saved.borrow_mut() = record.clone();
        if let Some(row) = saved_row.upgrade() {
            row.set_subtitle(&runtime_summary(&record));
        }
        saved_callback(record);
    });

    let editor_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(180)
        .reveal_child(false)
        .child(&editor_host)
        .build();

    panel.append(&revealer);

    let host = editor_host.downgrade();
    let reveal = revealer.downgrade();
    let configure_button = configure.downgrade();
    let configure_row = row.downgrade();
    let on_cancel: Rc<dyn Fn()> = Rc::new(move || {
        if let Some(host) = host.upgrade() {
            while let Some(child) = host.first_child() {
                host.remove(&child);
            }
        }
        if let Some(revealer) = reveal.upgrade() {
            revealer.set_reveal_child(false);
        }
        if let Some(button) = configure_button.upgrade() {
            button.set_visible(true);
        }
        if let Some(row) = configure_row.upgrade() {
            row.set_visible(true);
        }
    });

    let owner = window.downgrade();
    let host_for_open = editor_host.downgrade();
    let reveal_for_open = revealer.downgrade();
    let button_for_open = configure.downgrade();
    let row_for_open = row.downgrade();
    configure.connect_clicked(move |_| {
        let (Some(window), Some(host), Some(revealer), Some(button), Some(row)) = (
            owner.upgrade(),
            host_for_open.upgrade(),
            reveal_for_open.upgrade(),
            button_for_open.upgrade(),
            row_for_open.upgrade(),
        ) else {
            return;
        };
        button.set_visible(false);
        row.set_visible(false);
        host.append(&windows_options_editor(
            &window,
            &current.borrow().clone(),
            save_and_refresh.clone(),
            on_cancel.clone(),
        ));
        revealer.set_reveal_child(true);
    });
    // Keep per-game options visible as soon as the details page opens.
    configure.emit_clicked();
    panel
}

fn runtime_summary(record: &Value) -> String {
    if record["runtime"] == "proton" {
        record["proton_path"]
            .as_str()
            .and_then(|path| std::path::Path::new(path).file_name())
            .map(|name| format!("Proton · {}", name.to_string_lossy()))
            .unwrap_or_else(|| tr("GE-Proton (automatic)").into())
    } else {
        "Wine".into()
    }
}

fn windows_options_editor(
    parent: &adw::ApplicationWindow,
    record: &Value,
    saved: Rc<dyn Fn(Value)>,
    cancel_editor: Rc<dyn Fn()>,
) -> gtk::Box {
    let Some(id) = record["id"].as_str().map(str::to_owned) else {
        return gtk::Box::new(gtk::Orientation::Vertical, 0);
    };
    let initial = windows_options_for_record(record);
    let global = installer()
        .map(|manager| manager.windows_global_options())
        .unwrap_or_default();
    let initial_runtime = record["runtime"] == "proton";
    let initial_path = record["proton_path"].as_str().map(PathBuf::from);
    let executable = record["exports"][0]["wine_args"][0]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let editor = gtk::Box::new(gtk::Orientation::Vertical, 10);
    editor.add_css_class("packlift-windows-options-editor");
    let cancel = text_button(tr("Cancel"));
    let save = text_button(tr("Save"));
    save.add_css_class("suggested-action");
    let advanced_toggle = gtk::Switch::builder().valign(gtk::Align::Center).build();
    let advanced_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    advanced_box.append(&gtk::Label::new(Some(tr("Advanced"))));
    advanced_box.append(&advanced_toggle);
    advanced_toggle.update_property(&[gtk::accessible::Property::Label(tr(
        "Show advanced options",
    ))]);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    heading.append(&home_label(tr("Windows options"), "title-3"));
    let app_name = home_label(record["name"].as_str().unwrap_or(""), "dim-label");
    app_name.set_wrap(true);
    app_name.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    heading.append(&app_name);
    body.append(&heading);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let action_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    action_spacer.set_hexpand(true);
    actions.append(&cancel);
    actions.append(&action_spacer);
    actions.append(&advanced_box);
    actions.append(&save);
    body.append(&actions);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(tr("Search options")));
    search.set_hexpand(true);
    body.append(&search);

    let stack = gtk::Stack::new();
    stack.set_vhomogeneous(false);
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    let switcher = gtk::StackSwitcher::new();
    switcher.set_stack(Some(&stack));
    switcher.set_halign(gtk::Align::Fill);
    switcher.set_hexpand(true);
    let switcher_widget = switcher.clone().upcast::<gtk::Widget>();
    wrap_widget_labels(&switcher_widget);
    body.append(&switcher);
    body.append(&stack);
    let status = gtk::Label::new(Some(tr("Settings are ready.")));
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status.add_css_class("dim-label");
    body.append(&status);
    let dirty = Rc::new(Cell::new(false));
    save.set_sensitive(false);
    editor.append(&body);

    let groups = Rc::new(RefCell::new(Vec::<SearchGroup>::new()));
    let pages = [
        ("game-info", tr("Game info")),
        ("game-options", tr("Game options")),
        ("runner-options", tr("Runner options")),
        ("system-options", tr("System options")),
    ];
    let mut page_boxes = HashMap::new();
    for (name, label) in pages {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_top(8);
        page.set_margin_bottom(8);
        page.set_hexpand(true);
        stack.add_titled(&page, Some(name), label);
        page_boxes.insert(name, page);
    }
    let game_info = page_boxes.remove("game-info").expect("Game info page");
    let game_options = page_boxes
        .remove("game-options")
        .expect("Game options page");
    let runner_options = page_boxes
        .remove("runner-options")
        .expect("Runner options page");
    let system_options = page_boxes
        .remove("system-options")
        .expect("System options page");

    let (info_group, info_index) =
        add_group(&game_info, &groups, "Application", "game-info", false);
    let app_name = record["name"].as_str().unwrap_or(tr("Windows program"));
    let app_row = adw::ActionRow::builder()
        .title(tr("Name"))
        .subtitle(app_name)
        .build();
    info_group.add(&app_row);
    track(&groups, info_index, &app_row, "Name Application", false);
    let exe_row = adw::ActionRow::builder()
        .title(tr("Executable"))
        .subtitle(&executable)
        .subtitle_lines(2)
        .build();
    exe_row.set_tooltip_text(Some(&executable));
    info_group.add(&exe_row);
    track(
        &groups,
        info_index,
        &exe_row,
        &format!("Executable {executable}"),
        false,
    );
    let prefix = (record["isolated_prefix"] == true).then(|| {
        record["game_prefix_name"]
            .as_str()
            .map(|name| name.to_owned())
            .unwrap_or_else(|| tr("Separate game prefix").into())
    });
    let prefix_row = adw::ActionRow::builder()
        .title(tr("Wine prefix"))
        .subtitle(prefix.as_deref().unwrap_or(tr("Shared Windows prefix")))
        .subtitle_lines(2)
        .build();
    info_group.add(&prefix_row);
    track(&groups, info_index, &prefix_row, "Wine prefix", false);

    let (game_group, game_index) =
        add_group(&game_options, &groups, "Launch", "game-options", false);
    let directory = adw::EntryRow::builder()
        .title(tr("Working directory"))
        .build();
    directory.set_text(record["launch_directory"].as_str().unwrap_or_default());
    directory.set_tooltip_text(Some(tr("Leave empty to use the executable folder.")));
    let browse = gtk::Button::from_icon_name("folder-open-symbolic");
    browse.add_css_class("flat");
    browse.set_valign(gtk::Align::Center);
    browse.set_tooltip_text(Some(tr("Choose working directory…")));
    directory.add_suffix(&browse);
    let owner = parent.downgrade();
    let target = directory.downgrade();
    browse.connect_clicked(move |_| {
        if let Some(parent) = owner.upgrade() {
            let target = target.clone();
            gtk::FileDialog::builder()
                .title(tr("Choose working directory…"))
                .build()
                .select_folder(Some(&parent), gio::Cancellable::NONE, move |result| {
                    if let (Some(row), Ok(folder)) = (target.upgrade(), result) {
                        if let Some(path) = folder.path() {
                            row.set_text(&path.to_string_lossy());
                        }
                    }
                });
        }
    });
    game_group.add(&directory);
    track(&groups, game_index, &directory, "Working directory", false);
    let arguments = adw::EntryRow::builder()
        .title(tr("Launch arguments"))
        .build();
    arguments.set_text(record["launch_arguments"].as_str().unwrap_or_default());
    game_group.add(&arguments);
    track(&groups, game_index, &arguments, "Launch arguments", false);
    let game_id = adw::EntryRow::builder()
        .title(tr("Game ID (Proton)"))
        .build();
    game_id.set_text(record["game_id"].as_str().unwrap_or_default());
    game_id.set_tooltip_text(Some(tr(
        "Enter a Proton game ID like umu-1234 or leave empty.",
    )));
    game_id.set_sensitive(initial_runtime);
    game_group.add(&game_id);
    track(&groups, game_index, &game_id, "Game ID Proton", false);
    let isolated = adw::SwitchRow::builder()
        .title(tr("Use a separate Wine prefix"))
        .subtitle(tr("Keep this game's Windows files and settings separate."))
        .active(record["isolated_prefix"] == true)
        .visible(record["game_shortcut"] == true)
        .build();
    game_group.add(&isolated);
    track(
        &groups,
        game_index,
        &isolated,
        "Separate Wine prefix",
        false,
    );

    let (environment_group, environment_index) =
        add_group(&game_options, &groups, "Environment", "game-options", false);
    let env_view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .monospace(true)
        .left_margin(10)
        .right_margin(10)
        .top_margin(8)
        .bottom_margin(8)
        .build();
    let env_buffer = env_view.buffer();
    if let Some(entries) = record["launch_environment"].as_object() {
        env_buffer.set_text(
            &entries
                .iter()
                .filter_map(|(key, value)| value.as_str().map(|value| format!("{key}={value}")))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let env_scroll = gtk::ScrolledWindow::builder()
        .child(&env_view)
        .min_content_height(130)
        .max_content_height(220)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    env_scroll.add_css_class("card");
    environment_group.add(&env_scroll);
    track(
        &groups,
        environment_index,
        &env_scroll,
        "Environment variables NAME VALUE",
        false,
    );
    let env_help = home_label(
        tr("Use one NAME=VALUE pair per line. Values are passed as environment variables, never as shell commands."),
        "dim-label",
    );
    env_help.set_wrap(true);
    env_help.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    game_options.append(&env_help);

    let runtime_group = add_group(&runner_options, &groups, "Runtime", "runner-options", false);
    let runtime = adw::ComboRow::builder().title(tr("Wine version")).build();
    runtime.set_factory(Some(&runtime_name_factory()));
    runtime.set_list_factory(Some(&runtime_name_factory()));
    runtime.set_model(Some(&gtk::StringList::new(&[
        "Wine",
        tr("GE-Proton (automatic)"),
    ])));
    runtime.set_selected(if initial_runtime { 1 } else { 0 });
    runtime_group.0.add(&runtime);
    track(
        &groups,
        runtime_group.1,
        &runtime,
        "Wine Proton runtime version",
        false,
    );

    let compatibility_group = add_group(
        &runner_options,
        &groups,
        "Compatibility",
        "runner-options",
        false,
    );
    let default_runner = initial.runner.clone();
    let inherited_runner = global.runner.clone();
    let (dxvk, _, _) = add_switch(
        &compatibility_group.0,
        "Enable DXVK",
        default_runner.dxvk,
        SwitchSettings::new(
            &groups,
            compatibility_group.1,
            inherited_runner.dxvk.unwrap_or(true),
            false,
            &status,
            &dirty,
        ),
    );
    let (vkd3d, _, _) = add_switch(
        &compatibility_group.0,
        "Enable VKD3D-Proton",
        default_runner.vkd3d,
        SwitchSettings::new(
            &groups,
            compatibility_group.1,
            inherited_runner.vkd3d.unwrap_or(true),
            false,
            &status,
            &dirty,
        ),
    );
    let (esync, _, _) = add_switch(
        &compatibility_group.0,
        "Enable Esync",
        default_runner.esync,
        SwitchSettings::new(
            &groups,
            compatibility_group.1,
            inherited_runner.esync.unwrap_or(true),
            false,
            &status,
            &dirty,
        ),
    );
    let (fsync, _, _) = add_switch(
        &compatibility_group.0,
        "Enable Fsync",
        default_runner.fsync,
        SwitchSettings::new(
            &groups,
            compatibility_group.1,
            inherited_runner.fsync.unwrap_or(true),
            false,
            &status,
            &dirty,
        ),
    );
    let proton_help = home_label(
        tr("These controls apply to Proton. They remain saved when Wine is selected."),
        "dim-label",
    );
    proton_help.set_wrap(true);
    proton_help.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    runner_options.append(&proton_help);
    let proton_group = compatibility_group.0.clone();

    let (runner_advanced_group, runner_advanced_index) = add_group(
        &runner_options,
        &groups,
        "Proton support",
        "runner-options",
        true,
    );
    let (fsr, _, _) = add_switch(
        &runner_advanced_group,
        "Enable fullscreen FSR",
        default_runner.fsr,
        SwitchSettings::new(
            &groups,
            runner_advanced_index,
            inherited_runner.fsr.unwrap_or(false),
            true,
            &status,
            &dirty,
        ),
    );
    let (battleye, _, _) = add_switch(
        &runner_advanced_group,
        "Enable BattlEye runtime support",
        default_runner.battleye_runtime,
        SwitchSettings::new(
            &groups,
            runner_advanced_index,
            inherited_runner.battleye_runtime.unwrap_or(false),
            true,
            &status,
            &dirty,
        ),
    );
    let (easy_eac, _, _) = add_switch(
        &runner_advanced_group,
        "Enable Easy Anti-Cheat runtime support",
        default_runner.easy_anti_cheat_runtime,
        SwitchSettings::new(
            &groups,
            runner_advanced_index,
            inherited_runner.easy_anti_cheat_runtime.unwrap_or(false),
            true,
            &status,
            &dirty,
        ),
    );
    let debug = adw::ComboRow::builder()
        .title(tr("Output debugging info"))
        .build();
    let inherited_debug = match inherited_runner.debug_level.as_deref().unwrap_or("off") {
        "basic" => tr("Basic"),
        "verbose" => tr("Verbose"),
        _ => tr("Off"),
    };
    let debug_labels = [
        tr("Inherit ({value})").replace("{value}", inherited_debug),
        tr("Off").to_owned(),
        tr("Basic").to_owned(),
        tr("Verbose").to_owned(),
    ];
    let debug_label_refs = debug_labels.iter().map(String::as_str).collect::<Vec<_>>();
    debug.set_model(Some(&gtk::StringList::new(&debug_label_refs)));
    debug.set_selected(match default_runner.debug_level.as_deref() {
        None => 0,
        Some("off") => 1,
        Some("basic") => 2,
        Some("verbose") => 3,
        _ => 0,
    });
    runner_advanced_group.add(&debug);
    track(
        &groups,
        runner_advanced_index,
        &debug,
        "Output debugging info logs",
        true,
    );
    let debug_initial = default_runner.debug_level.clone();
    let debug_changed = Rc::new(Cell::new(false));
    let debug_changed_signal = debug_changed.clone();
    let dirty_debug = dirty.clone();
    let status_debug = status.downgrade();
    debug.connect_selected_notify(move |_| {
        debug_changed_signal.set(true);
        dirty_debug.set(true);
        if let Some(status) = status_debug.upgrade() {
            status.set_text(tr("Unsaved changes"));
        }
    });
    let (dll_group, dll_group_index) = add_group(
        &runner_options,
        &groups,
        "DLL overrides",
        "runner-options",
        true,
    );
    let dlls = adw::EntryRow::builder().title(tr("DLL overrides")).build();
    dlls.set_text(
        &default_runner
            .dll_overrides
            .as_ref()
            .into_iter()
            .flatten()
            .map(|item| format!("{}={}", item.name, item.mode))
            .collect::<Vec<_>>()
            .join("; "),
    );
    dlls.set_tooltip_text(Some(tr("Example: d3d11=native,builtin; dxgi=builtin")));
    dll_group.add(&dlls);
    track(&groups, dll_group_index, &dlls, "DLL overrides", true);
    let anti_cheat_note = home_label(
        tr("These switches request Proton compatibility runtimes. Game and anti-cheat support still depends on the publisher."),
        "dim-label",
    );
    anti_cheat_note.set_wrap(true);
    anti_cheat_note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    runner_options.append(&anti_cheat_note);

    let (system_group, system_index) = add_group(
        &system_options,
        &groups,
        "GPU and overlays",
        "system-options",
        false,
    );
    let capability_note = gtk::Label::new(Some(tr("Checking optional launch tools…")));
    capability_note.set_wrap(true);
    capability_note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    capability_note.set_xalign(0.0);
    capability_note.add_css_class("dim-label");
    system_options.append(&capability_note);
    let gpu = adw::ComboRow::builder().title(tr("GPU")).build();
    gpu.set_model(Some(&gtk::StringList::new(&[
        tr("Auto (inherited)"),
        tr("Auto"),
    ])));
    system_group.add(&gpu);
    track(&groups, system_index, &gpu, "GPU graphics card", false);
    let gpu_initial = initial.system.gpu.clone();
    let gpu_ids = Rc::new(RefCell::new(vec!["auto".to_owned(), "auto".to_owned()]));
    let gpu_changed = Rc::new(Cell::new(false));
    let gpu_guard = Rc::new(Cell::new(false));
    let gpu_changed_signal = gpu_changed.clone();
    let gpu_guard_signal = gpu_guard.clone();
    let dirty_gpu = dirty.clone();
    let status_gpu = status.downgrade();
    gpu.connect_selected_notify(move |_| {
        if !gpu_guard_signal.get() {
            gpu_changed_signal.set(true);
            dirty_gpu.set(true);
            if let Some(status) = status_gpu.upgrade() {
                status.set_text(tr("Unsaved changes"));
            }
        }
    });
    let inherited_system = global.system.clone();
    let (mango, _, _) = add_switch(
        &system_group,
        "FPS counter (MangoHud)",
        initial.system.mango_hud,
        SwitchSettings::new(
            &groups,
            system_index,
            inherited_system.mango_hud.unwrap_or(false),
            false,
            &status,
            &dirty,
        ),
    );
    let (game_mode, _, _) = add_switch(
        &system_group,
        "Enable GameMode",
        initial.system.game_mode,
        SwitchSettings::new(
            &groups,
            system_index,
            inherited_system.game_mode.unwrap_or(false),
            false,
            &status,
            &dirty,
        ),
    );

    let (scope_toggle_group, scope_toggle_index) = add_group(
        &system_options,
        &groups,
        "Gamescope launch",
        "system-options",
        false,
    );
    let (gamescope, _, gamescope_switch) = add_switch(
        &scope_toggle_group,
        "Enable Gamescope",
        initial.system.gamescope,
        SwitchSettings::new(
            &groups,
            scope_toggle_index,
            inherited_system.gamescope.unwrap_or(false),
            false,
            &status,
            &dirty,
        ),
    );
    let (scope_group, scope_index) = add_group(
        &system_options,
        &groups,
        "Gamescope options",
        "system-options",
        true,
    );
    let (hdr, _, _) = add_switch(
        &scope_group,
        "Enable HDR (experimental)",
        initial.system.hdr,
        SwitchSettings::new(
            &groups,
            scope_index,
            inherited_system.hdr.unwrap_or(false),
            true,
            &status,
            &dirty,
        ),
    );
    let resolution = adw::EntryRow::builder()
        .title(tr("Game resolution"))
        .build();
    resolution.set_text(initial.system.resolution.as_deref().unwrap_or_default());
    resolution.set_tooltip_text(Some(tr("Example: 1920x1080")));
    scope_group.add(&resolution);
    track(
        &groups,
        scope_index,
        &resolution,
        "Game resolution width height",
        true,
    );
    let window_mode = adw::ComboRow::builder().title(tr("Window mode")).build();
    window_mode.set_model(Some(&gtk::StringList::new(&[
        tr("Inherit (Fullscreen)"),
        tr("Fullscreen"),
        tr("Borderless"),
        tr("Windowed"),
    ])));
    window_mode.set_selected(match initial.system.window_mode.as_deref() {
        None => 0,
        Some("fullscreen") => 1,
        Some("borderless") => 2,
        Some("windowed") => 3,
        _ => 0,
    });
    scope_group.add(&window_mode);
    track(
        &groups,
        scope_index,
        &window_mode,
        "Window mode fullscreen borderless",
        true,
    );
    let window_mode_initial = initial.system.window_mode.clone();
    let window_mode_changed = Rc::new(Cell::new(false));
    let mode_signal = window_mode_changed.clone();
    let dirty_mode = dirty.clone();
    let status_mode = status.downgrade();
    window_mode.connect_selected_notify(move |_| {
        mode_signal.set(true);
        dirty_mode.set(true);
        if let Some(status) = status_mode.upgrade() {
            status.set_text(tr("Unsaved changes"));
        }
    });
    let fps = adw::EntryRow::builder()
        .title(tr("Framerate limiter"))
        .build();
    fps.set_text(
        initial
            .system
            .fps_limit
            .map(|value| value.to_string())
            .as_deref()
            .unwrap_or_default(),
    );
    fps.set_tooltip_text(Some(tr(
        "FPS limit from 1 to 1000; leave empty to inherit.",
    )));
    scope_group.add(&fps);
    track(&groups, scope_index, &fps, "Framerate limiter FPS", true);
    let gamescope_initial = initial.system.gamescope.unwrap_or(false);
    scope_group.set_sensitive(gamescope_initial);
    let scope_weak = scope_group.downgrade();
    gamescope_switch.connect_active_notify(move |switch| {
        if let Some(group) = scope_weak.upgrade() {
            group.set_sensitive(switch.is_active());
        }
    });

    let (performance_group, performance_index) = add_group(
        &system_options,
        &groups,
        "Performance",
        "system-options",
        true,
    );
    let cpu = adw::EntryRow::builder()
        .title(tr("Restrict number of CPU cores"))
        .build();
    cpu.set_text(
        initial
            .system
            .cpu_limit
            .map(|value| value.to_string())
            .as_deref()
            .unwrap_or_default(),
    );
    cpu.set_tooltip_text(Some(tr(
        "Use a positive number of cores; leave empty to inherit.",
    )));
    performance_group.add(&cpu);
    track(
        &groups,
        performance_index,
        &cpu,
        "Restrict number CPU cores",
        true,
    );
    let prefer_system = adw::ActionRow::builder()
        .title(tr("Prefer system libraries"))
        .subtitle(tr(
            "No supported equivalent is available for this Wine/Proton runtime.",
        ))
        .build();
    performance_group.add(&prefer_system);
    track(
        &groups,
        performance_index,
        &prefer_system,
        "Prefer system libraries",
        true,
    );
    let _prefer_system_value = initial.system.prefer_system_libraries;

    let categories = groups.clone();
    let stack_weak = stack.downgrade();
    let search_weak = search.downgrade();
    let advanced_weak = advanced_toggle.downgrade();
    search.connect_search_changed(move |_| {
        let (Some(search), Some(stack), Some(advanced)) = (
            search_weak.upgrade(),
            stack_weak.upgrade(),
            advanced_weak.upgrade(),
        ) else {
            return;
        };
        filter_options(&categories, &search.text(), advanced.is_active(), &stack);
    });
    let categories = groups.clone();
    let stack_weak = stack.downgrade();
    let search_weak = search.downgrade();
    advanced_toggle.connect_active_notify(move |advanced| {
        if let (Some(search), Some(stack)) = (search_weak.upgrade(), stack_weak.upgrade()) {
            filter_options(&categories, &search.text(), advanced.is_active(), &stack);
        }
    });

    mark_inputs_dirty(
        &dirty,
        &status,
        &[
            directory.clone().upcast(),
            arguments.clone().upcast(),
            game_id.clone().upcast(),
            dlls.clone().upcast(),
            resolution.clone().upcast(),
            fps.clone().upcast(),
            cpu.clone().upcast(),
        ],
        &[],
        &[isolated.clone().upcast()],
        &env_buffer,
    );
    // The four principal compatibility controls use the same inherited-state handling.
    // Their switches and Reset actions mark the form dirty as they change.
    let proton_group_weak = proton_group.downgrade();
    let proton_advanced_group_weak = runner_advanced_group.downgrade();
    let game_id_weak = game_id.downgrade();
    let runtime_versions = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let gpu_ids_save = gpu_ids.clone();
    let runtime_guard = Rc::new(Cell::new(true));
    let runtime_guard_signal = runtime_guard.clone();
    let dirty_runtime = dirty.clone();
    let status_runtime = status.downgrade();
    runtime.connect_selected_notify(move |row| {
        if let Some(group) = proton_group_weak.upgrade() {
            group.set_sensitive(row.selected() != 0);
        }
        if let Some(game_id) = game_id_weak.upgrade() {
            game_id.set_sensitive(row.selected() != 0);
        }
        if let Some(group) = proton_advanced_group_weak.upgrade() {
            group.set_sensitive(row.selected() != 0);
        }
        if !runtime_guard_signal.get() {
            dirty_runtime.set(true);
            if let Some(status) = status_runtime.upgrade() {
                status.set_text(tr("Unsaved changes"));
            }
        }
    });

    let groups_body = body.clone();
    let save_weak = save.downgrade();
    let status_weak = status.downgrade();
    let capability_note_weak = capability_note.downgrade();
    let versions = runtime_versions.clone();
    let gpu_widget = gpu.downgrade();
    let gpu_ids_load = gpu_ids.clone();
    let gpu_guard_load = gpu_guard.clone();
    let runtime_load = runtime.downgrade();
    let runtime_guard_load = runtime_guard.clone();
    let proton_group_load = proton_group.downgrade();
    let initial_path_load = initial_path.clone();
    let initial_gpu_load = initial.system.gpu.clone();
    let initial_runtime_load = initial_runtime;
    let started = Rc::new(Cell::new(false));
    let started_load = started.clone();
    body.connect_map(move |_| {
        if started_load.replace(true) {
            return;
        }
        let (Some(save), Some(status), Some(runtime), Some(gpu), Some(proton_group), Some(capability_note)) = (
            save_weak.upgrade(),
            status_weak.upgrade(),
            runtime_load.upgrade(),
            gpu_widget.upgrade(),
            proton_group_load.upgrade(),
            capability_note_weak.upgrade(),
        ) else {
            return;
        };
        let versions = versions.clone();
        let gpu_ids = gpu_ids_load.clone();
        let gpu_guard = gpu_guard_load.clone();
        let runtime_guard = runtime_guard_load.clone();
        let initial_path = initial_path_load.clone();
        let initial_gpu = initial_gpu_load.clone();
        let groups_body = groups_body.clone();
        glib::MainContext::default().spawn_local(async move {
            let loaded = gio::spawn_blocking(|| {
                installer().map(|manager| {
                    (
                        manager.installed_proton_versions(),
                        manager.windows_capabilities(),
                    )
                })
            })
            .await;
            let (mut available, capabilities) = match loaded {
                Ok(Ok(result)) => result,
                _ => {
                    status.set_text(tr("Could not load Windows runtime options."));
                    status.add_css_class("error");
                    return;
                }
            };
            let missing = initial_path
                .as_ref()
                .is_some_and(|path| !available.contains(path));
            if let Some(path) = initial_path.clone().filter(|_| missing) {
                available.push(path);
            }
            let mut labels = vec!["Wine".to_owned(), tr("GE-Proton (automatic)").into()];
            labels.extend(available.iter().map(|path| {
                format!(
                    "Proton · {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )
            }));
            let labels = labels.iter().map(String::as_str).collect::<Vec<_>>();
            runtime_guard.set(true);
            runtime.set_model(Some(&gtk::StringList::new(&labels)));
            let selected = if initial_runtime_load {
                if missing {
                    (available.len() + 1) as u32
                } else {
                    initial_path
                        .as_ref()
                        .and_then(|path| available.iter().position(|version| version == path))
                        .map_or(1, |index| (index + 2) as u32)
                }
            } else {
                0
            };
            runtime.set_selected(selected);
            runtime_guard.set(false);
            *versions.borrow_mut() = available;
            proton_group.set_sensitive(runtime.selected() != 0);

            let mut gpu_labels = vec![tr("Auto (inherited)").to_owned(), tr("Auto").to_owned()];
            let mut ids = vec!["auto".to_owned(), "auto".to_owned()];
            for device in capabilities.gpus {
                gpu_labels.push(device.name);
                ids.push(device.id);
            }
            gpu_guard.set(true);
            *gpu_ids.borrow_mut() = ids;
            let gpu_label_refs = gpu_labels.iter().map(String::as_str).collect::<Vec<_>>();
            gpu.set_model(Some(&gtk::StringList::new(&gpu_label_refs)));
            gpu.set_selected(match initial_gpu.as_deref() {
                Some(value) => gpu_ids
                    .borrow()
                    .iter()
                    .position(|id| id == value)
                    .unwrap_or(1) as u32,
                None => 0,
            });
            gpu_guard.set(false);
            if missing {
                status.set_text(tr(
                    "The saved Proton version is missing. Choose a different runtime.",
                ));
                status.add_css_class("error");
            } else {
                status.set_text(tr("Settings are ready."));
            }
            let unavailable = [
                ("gamescope", "Gamescope"),
                ("mangohud", "MangoHud"),
                ("gamemoderun", "GameMode"),
                ("taskset", "CPU affinity"),
                ("switcherooctl", "GPU selection"),
            ]
            .into_iter()
            .filter(|(tool, _)| {
                let available = capabilities.tools.contains(*tool)
                    || (matches!(*tool, "gamescope" | "mangohud")
                        && capabilities.sandbox_tools.contains(*tool));
                !available
            })
            .map(|(_, label)| label)
            .collect::<Vec<_>>();
            if unavailable.is_empty() {
                capability_note.set_text(tr("Optional launch tools are available."));
            } else {
                capability_note.set_text(
                    &tr("Some optional launch tools are unavailable; affected settings will be skipped: {tools}.")
                        .replace("{tools}", &unavailable.join(", ")),
                );
            }
            save.set_sensitive(true);
            groups_body.set_sensitive(true);
        });
    });

    let app_hold = parent.application().map(|app| app.downgrade());
    let id_save = id.clone();
    let initial_options_save = initial.clone();
    let runtime_versions_save = runtime_versions.clone();
    let env_buffer_save = env_buffer.clone();
    let gpu_ids_save_state = gpu_ids_save.clone();
    let gpu_changed_save = gpu_changed.clone();
    let gpu_initial_save = gpu_initial.clone();
    let debug_initial_save = debug_initial.clone();
    let debug_changed_save = debug_changed.clone();
    let mode_initial_save = window_mode_initial.clone();
    let mode_changed_save = window_mode_changed.clone();
    let (dxvk_save, vkd3d_save, esync_save, fsync_save, fsr_save, battleye_save, eac_save) = (
        dxvk.clone(),
        vkd3d.clone(),
        esync.clone(),
        fsync.clone(),
        fsr.clone(),
        battleye.clone(),
        easy_eac.clone(),
    );
    let (mango_save, game_mode_save, gamescope_save, hdr_save) = (
        mango.clone(),
        game_mode.clone(),
        gamescope.clone(),
        hdr.clone(),
    );
    let dirty_save = dirty.clone();
    let (
        directory,
        arguments,
        game_id,
        isolated,
        runtime,
        debug,
        gpu,
        window_mode,
        resolution,
        fps,
        cpu,
        dlls,
        status_save,
        save_content,
    ) = (
        directory.downgrade(),
        arguments.downgrade(),
        game_id.downgrade(),
        isolated.downgrade(),
        runtime.downgrade(),
        debug.downgrade(),
        gpu.downgrade(),
        window_mode.downgrade(),
        resolution.downgrade(),
        fps.downgrade(),
        cpu.downgrade(),
        dlls.downgrade(),
        status.downgrade(),
        body.downgrade(),
    );
    save.connect_clicked(move |button| {
        let (
            Some(directory),
            Some(arguments),
            Some(game_id),
            Some(isolated),
            Some(runtime),
            Some(debug),
            Some(gpu),
            Some(window_mode),
            Some(resolution),
            Some(fps),
            Some(cpu),
            Some(dlls),
            Some(status),
            Some(content),
        ) = (
            directory.upgrade(),
            arguments.upgrade(),
            game_id.upgrade(),
            isolated.upgrade(),
            runtime.upgrade(),
            debug.upgrade(),
            gpu.upgrade(),
            window_mode.upgrade(),
            resolution.upgrade(),
            fps.upgrade(),
            cpu.upgrade(),
            dlls.upgrade(),
            status_save.upgrade(),
            save_content.upgrade(),
        )
        else {
            return;
        };
        let parse_number =
            |row: &adw::EntryRow, title: &str| -> std::result::Result<Option<u16>, String> {
                let text = row.text();
                let text = text.trim();
                if text.is_empty() {
                    Ok(None)
                } else {
                    text.parse::<u16>()
                        .map(Some)
                        .map_err(|_| format!("Enter a valid number for {title}."))
                }
            };
        let fps_limit = match parse_number(&fps, "Framerate limiter") {
            Ok(value) => value,
            Err(error) => {
                status.set_text(&error);
                status.add_css_class("error");
                return;
            }
        };
        let cpu_limit = match parse_number(&cpu, "CPU core limit") {
            Ok(value) => value,
            Err(error) => {
                status.set_text(&error);
                status.add_css_class("error");
                return;
            }
        };
        let dll_text = dlls.text();
        let mut overrides = Vec::new();
        for item in dll_text
            .split(';')
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let Some((name, mode)) = item.split_once('=') else {
                status.set_text(tr("Use DLL entries like d3d11=native,builtin."));
                status.add_css_class("error");
                return;
            };
            overrides.push(DllOverride {
                name: name.trim().to_owned(),
                mode: mode.trim().to_owned(),
            });
        }
        let debug_value = match debug.selected() {
            0 => None,
            1 => Some("off".to_owned()),
            2 => Some("basic".to_owned()),
            _ => Some("verbose".to_owned()),
        };
        let mut advanced = initial_options_save.clone();
        advanced.runner.dxvk = dxvk_save.get();
        advanced.runner.vkd3d = vkd3d_save.get();
        advanced.runner.esync = esync_save.get();
        advanced.runner.fsync = fsync_save.get();
        advanced.runner.fsr = fsr_save.get();
        advanced.runner.battleye_runtime = battleye_save.get();
        advanced.runner.easy_anti_cheat_runtime = eac_save.get();
        advanced.runner.dll_overrides = Some(overrides);
        advanced.runner.debug_level = if debug_changed_save.get() {
            debug_value
        } else {
            debug_initial_save.clone()
        };
        advanced.system.mango_hud = mango_save.get();
        advanced.system.game_mode = game_mode_save.get();
        advanced.system.gamescope = gamescope_save.get();
        advanced.system.hdr = hdr_save.get();
        advanced.system.gpu = if gpu_changed_save.get() {
            gpu_ids_save_state
                .borrow()
                .get(gpu.selected() as usize)
                .cloned()
        } else {
            gpu_initial_save.clone()
        };
        advanced.system.window_mode = if mode_changed_save.get() {
            match window_mode.selected() {
                0 => None,
                1 => Some("fullscreen".into()),
                2 => Some("borderless".into()),
                _ => Some("windowed".into()),
            }
        } else {
            mode_initial_save.clone()
        };
        let resolution_text = resolution.text();
        advanced.system.resolution =
            (!resolution_text.trim().is_empty()).then(|| resolution_text.trim().to_owned());
        advanced.system.fps_limit = fps_limit;
        advanced.system.cpu_limit = cpu_limit;
        advanced.system.prefer_system_libraries =
            initial_options_save.system.prefer_system_libraries;

        let selection = runtime.selected();
        let runtime_name = if selection == 0 { "wine" } else { "proton" };
        let proton_path = selection
            .checked_sub(2)
            .and_then(|index| runtime_versions_save.borrow().get(index as usize).cloned());
        let directory_text = directory.text();
        let path = directory_text.trim();
        let environment = env_buffer_save
            .text(
                &env_buffer_save.start_iter(),
                &env_buffer_save.end_iter(),
                false,
            )
            .to_string();
        let options = WindowsLaunchOptions {
            working_directory: (!path.is_empty()).then(|| PathBuf::from(path)),
            arguments: arguments.text().to_string(),
            game_id: game_id.text().to_string(),
            isolated_prefix: isolated.is_active(),
            environment,
            disable_dxvk: !advanced.runner.dxvk.unwrap_or(true),
            disable_vkd3d: !advanced.runner.vkd3d.unwrap_or(true),
            disable_esync: !advanced.runner.esync.unwrap_or(true),
            disable_fsync: !advanced.runner.fsync.unwrap_or(true),
            advanced,
        };
        button.set_sensitive(false);
        content.set_sensitive(false);
        status.set_text(tr("Saving Windows options…"));
        status.remove_css_class("error");
        let id = id_save.clone();
        let hold = app_hold
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
            .map(|app| app.hold());
        let button = button.downgrade();
        let status = status.downgrade();
        let content = content.downgrade();
        let saved = saved.clone();
        let dirty = dirty_save.clone();
        glib::MainContext::default().spawn_local(async move {
            let _hold = hold;
            let result = gio::spawn_blocking(move || {
                installer()?.set_windows_launch_options(
                    &id,
                    runtime_name,
                    proton_path.as_deref(),
                    options,
                )
            })
            .await
            .unwrap_or_else(|_| {
                Err(PackliftError::Message(
                    tr("The operation ended unexpectedly.").into(),
                ))
            });
            if let Some(content) = content.upgrade() {
                content.set_sensitive(true);
            }
            if let Some(button) = button.upgrade() {
                button.set_sensitive(true);
            }
            match result {
                Ok(record) => {
                    dirty.set(false);
                    saved(record);
                    if let Some(status) = status.upgrade() {
                        status.set_text(tr("Windows options saved."));
                        status.remove_css_class("error");
                    }
                    if let Some(button) = button.upgrade() {
                        button.set_sensitive(false);
                    }
                }
                Err(error) => {
                    if let Some(status) = status.upgrade() {
                        status.set_text(&error.to_string());
                        status.add_css_class("error");
                    }
                }
            }
        });
    });

    cancel.connect_clicked(move |_| cancel_editor());
    filter_options(&groups, "", false, &stack);
    editor
}

fn add_group(
    page: &gtk::Box,
    groups: &Rc<RefCell<Vec<SearchGroup>>>,
    title: &'static str,
    page_name: &str,
    advanced: bool,
) -> (adw::PreferencesGroup, usize) {
    let group = adw::PreferencesGroup::builder().title(tr(title)).build();
    group.set_visible(!advanced);
    page.append(&group);
    let mut groups = groups.borrow_mut();
    let index = groups.len();
    groups.push(SearchGroup {
        widget: group.clone().upcast(),
        title: tr(title).to_ascii_lowercase(),
        page: page_name.into(),
        rows: Vec::new(),
    });
    if advanced {
        group.add_css_class("windows-advanced-options");
    }
    (group, index)
}

fn track(
    groups: &Rc<RefCell<Vec<SearchGroup>>>,
    group: usize,
    widget: &impl IsA<gtk::Widget>,
    keywords: &str,
    advanced: bool,
) {
    let widget = widget.clone().upcast::<gtk::Widget>();
    if let Ok(row) = widget.clone().downcast::<adw::ActionRow>() {
        row.set_title_lines(2);
        row.set_subtitle_lines(3);
    }
    groups.borrow_mut()[group]
        .rows
        .push((widget, keywords.to_ascii_lowercase(), advanced));
}

fn wrap_widget_labels(widget: &gtk::Widget) {
    if let Ok(label) = widget.clone().downcast::<gtk::Label>() {
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_ellipsize(gtk::pango::EllipsizeMode::None);
    }
    let mut child = widget.first_child();
    while let Some(child_widget) = child {
        wrap_widget_labels(&child_widget);
        child = child_widget.next_sibling();
    }
}

fn add_switch(
    group: &adw::PreferencesGroup,
    title: &'static str,
    initial: Option<bool>,
    settings: SwitchSettings<'_>,
) -> (Rc<Cell<Option<bool>>>, adw::ActionRow, gtk::Switch) {
    let SwitchSettings {
        groups,
        group_index,
        inherited_default: default,
        advanced,
        status,
        dirty,
    } = settings;
    let row = adw::ActionRow::builder()
        .title(tr(title))
        .subtitle(if initial.is_some() {
            tr("Custom for this app")
        } else if default {
            tr("Inherited · On")
        } else {
            tr("Inherited · Off")
        })
        .build();
    let switch = gtk::Switch::builder()
        .active(initial.unwrap_or(default))
        .valign(gtk::Align::Center)
        .build();
    switch.update_property(&[gtk::accessible::Property::Label(tr(title))]);
    let inherit = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .valign(gtk::Align::Center)
        .build();
    inherit.update_property(&[gtk::accessible::Property::Label(tr("Inherit"))]);
    inherit.set_visible(initial.is_some());
    inherit.set_tooltip_text(Some(tr("Use the inherited default for this option.")));
    row.add_suffix(&switch);
    row.add_suffix(&inherit);
    group.add(&row);
    track(groups, group_index, &row, title, advanced);

    let value = Rc::new(Cell::new(initial));
    let updating = Rc::new(Cell::new(false));
    let value_signal = value.clone();
    let updating_signal = updating.clone();
    let inherit_signal = inherit.downgrade();
    let row_signal = row.downgrade();
    let status_signal = status.downgrade();
    let dirty_signal = dirty.clone();
    switch.connect_active_notify(move |switch| {
        if updating_signal.get() {
            return;
        }
        value_signal.set(Some(switch.is_active()));
        if let Some(inherit) = inherit_signal.upgrade() {
            inherit.set_visible(true);
        }
        if let Some(row) = row_signal.upgrade() {
            row.set_subtitle(tr("Custom for this app"));
        }
        if let Some(status) = status_signal.upgrade() {
            status.set_text(tr("Unsaved changes"));
        }
        dirty_signal.set(true);
    });
    let value_reset = value.clone();
    let updating_reset = updating.clone();
    let switch_reset = switch.downgrade();
    let inherit_reset = inherit.downgrade();
    let row_reset = row.downgrade();
    let status_reset = status.downgrade();
    let dirty_reset = dirty.clone();
    inherit.connect_clicked(move |_| {
        value_reset.set(None);
        updating_reset.set(true);
        if let Some(switch) = switch_reset.upgrade() {
            switch.set_active(default);
        }
        updating_reset.set(false);
        if let Some(inherit) = inherit_reset.upgrade() {
            inherit.set_visible(false);
        }
        if let Some(row) = row_reset.upgrade() {
            row.set_subtitle(if default {
                tr("Inherited · On")
            } else {
                tr("Inherited · Off")
            });
        }
        if let Some(status) = status_reset.upgrade() {
            status.set_text(tr("Unsaved changes"));
        }
        dirty_reset.set(true);
    });
    (value, row, switch)
}

fn filter_options(
    groups: &Rc<RefCell<Vec<SearchGroup>>>,
    query: &str,
    advanced_enabled: bool,
    stack: &gtk::Stack,
) {
    let query = query.trim().to_ascii_lowercase();
    let groups = groups.borrow();
    let mut first_match = None;
    for group in groups.iter() {
        let group_matches = !query.is_empty() && group.title.contains(&query);
        let mut visible_count = 0;
        for (widget, text, advanced) in &group.rows {
            let row_matches = !query.is_empty() && text.contains(&query);
            let visible = if query.is_empty() {
                !advanced || advanced_enabled
            } else {
                group_matches || row_matches
            };
            widget.set_visible(visible);
            if visible {
                visible_count += 1;
            }
        }
        let visible = visible_count > 0;
        group.widget.set_visible(visible);
        if visible && first_match.is_none() {
            first_match = Some(group.page.as_str());
        }
    }
    if !query.is_empty() {
        if let Some(page) = first_match {
            stack.set_visible_child_name(page);
        }
    }
}

fn mark_inputs_dirty(
    dirty: &Rc<Cell<bool>>,
    status: &gtk::Label,
    entries: &[gtk::Widget],
    combos: &[gtk::Widget],
    switches: &[gtk::Widget],
    environment: &gtk::TextBuffer,
) {
    let mark = |dirty: &Rc<Cell<bool>>, status: &glib::WeakRef<gtk::Label>| {
        let dirty = dirty.clone();
        let status = status.clone();
        move || {
            dirty.set(true);
            if let Some(status) = status.upgrade() {
                status.set_text(tr("Unsaved changes"));
            }
        }
    };
    let status_weak = status.downgrade();
    for entry in entries {
        let callback = mark(dirty, &status_weak);
        if let Ok(entry) = entry.clone().downcast::<adw::EntryRow>() {
            entry.connect_changed(move |_| callback());
        }
    }
    for combo in combos {
        let callback = mark(dirty, &status_weak);
        if let Ok(combo) = combo.clone().downcast::<adw::ComboRow>() {
            combo.connect_selected_notify(move |_| callback());
        }
    }
    for switch in switches {
        let callback = mark(dirty, &status_weak);
        if let Ok(switch) = switch.clone().downcast::<adw::SwitchRow>() {
            switch.connect_active_notify(move |_| callback());
        }
    }
    let callback = mark(dirty, &status_weak);
    environment.connect_changed(move |_| callback());
}

fn runtime_name_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        item.set_child(Some(&runtime_name_label()));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(label), Some(name)) = (
            item.child().and_downcast::<gtk::Label>(),
            item.item().and_downcast::<gtk::StringObject>(),
        ) {
            let name = name.string();
            label.set_label(&name);
            label.set_tooltip_text(Some(&name));
        }
    });
    factory
}

fn runtime_name_label() -> gtk::Label {
    gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .ellipsize(gtk::pango::EllipsizeMode::None)
        .max_width_chars(36)
        .build()
}

#[cfg(test)]
fn find_button(root: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Ok(button) = root.clone().downcast::<gtk::Button>() {
        if button.label().as_deref() == Some(label) {
            return Some(button);
        }
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(button) = find_button(&widget, label) {
            return Some(button);
        }
        child = widget.next_sibling();
    }
    None
}

#[cfg(test)]
fn find_button_with_tooltip(root: &gtk::Widget, tooltip: &str) -> Option<gtk::Button> {
    if let Ok(button) = root.clone().downcast::<gtk::Button>() {
        if button.tooltip_text().as_deref() == Some(tooltip) {
            return Some(button);
        }
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(button) = find_button_with_tooltip(&widget, tooltip) {
            return Some(button);
        }
        child = widget.next_sibling();
    }
    None
}

#[cfg(test)]
fn find_stack(root: &gtk::Widget) -> Option<gtk::Stack> {
    if let Ok(stack) = root.clone().downcast::<gtk::Stack>() {
        return Some(stack);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(stack) = find_stack(&widget) {
            return Some(stack);
        }
        child = widget.next_sibling();
    }
    None
}

#[cfg(test)]
#[test]
fn options_search_finds_advanced_rows_and_selects_their_tab() {
    crate::with_gtk_test(|| {
        let stack = gtk::Stack::new();
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        stack.add_titled(&page, Some("runner-options"), "Runner options");
        let group = adw::PreferencesGroup::builder()
            .title("Proton support")
            .build();
        page.append(&group);
        let row = gtk::Label::new(Some("Enable fullscreen FSR"));
        group.add(&row);
        let groups = Rc::new(RefCell::new(vec![SearchGroup {
            widget: group.clone().upcast(),
            title: "proton support".into(),
            page: "runner-options".into(),
            rows: vec![(row.clone().upcast(), "enable fullscreen fsr".into(), true)],
        }]));

        filter_options(&groups, "", false, &stack);
        assert!(!row.is_visible());
        assert!(!group.is_visible());

        filter_options(&groups, "fsr", false, &stack);
        assert!(row.is_visible());
        assert!(group.is_visible());
        assert_eq!(
            stack.visible_child_name().as_deref(),
            Some("runner-options")
        );

        filter_options(&groups, "", true, &stack);
        assert!(row.is_visible());
    });
}

#[cfg(test)]
#[test]
fn runtime_names_wrap_instead_of_losing_the_version_suffix() {
    crate::with_gtk_test(|| {
        let row = runtime_name_label();
        let name = "Proton · GE-Proton-very-long-name-12.345";
        row.set_label(name);
        let layout = row.layout();
        layout.set_width(150 * gtk::pango::SCALE);
        assert!(layout.line_count() > 1);
        assert!(!layout.is_ellipsized());
        assert_eq!(layout.text(), name);
    });
}

#[cfg(test)]
#[test]
fn windows_options_are_expanded_inside_the_existing_details_screen() {
    crate::with_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.luis_gustavo_git_hub.Packlift.InlineWindowsOptionsTest")
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = adw::ApplicationWindow::builder().application(&app).build();
        let record = serde_json::json!({
            "id": "inline-options-test",
            "name": "A very long Windows game title that should wrap",
            "method": "wine",
            "runtime": "proton",
            "exports": [{ "wine_args": ["/games/example/game.exe"] }]
        });
        let panel = launch_settings(&window, &record, |_| {});
        window.set_content(Some(&panel));
        let details = window.child().expect("details content");

        let configure = find_button(&details, tr("Configure…")).expect("configure button");
        assert!(!configure.is_visible());
        assert_eq!(window.child().as_ref(), Some(&details));
        let stack = find_stack(&details).expect("inline options tabs");
        assert!(stack.child_by_name("runner-options").is_some());
        assert!(stack.child_by_name("system-options").is_some());
        assert_eq!(app.windows().len(), 1);
    });
}

#[cfg(test)]
#[test]
fn windows_option_rows_allow_long_labels_and_subtitles_to_wrap() {
    crate::with_gtk_test(|| {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let groups = Rc::new(RefCell::new(Vec::<SearchGroup>::new()));
        let (group, index) = add_group(&page, &groups, "Runner", "runner-options", false);
        let row = adw::ActionRow::builder()
            .title("Long option name that needs multiple lines")
            .subtitle("Long option description that should wrap on a narrow details panel")
            .build();
        group.add(&row);
        track(&groups, index, &row, "long option", false);

        assert_eq!(row.title_lines(), 2);
        assert_eq!(row.subtitle_lines(), 3);
    });
}

#[cfg(test)]
#[test]
fn windows_defaults_settings_panel_is_available_and_inherited_switches_use_global_value() {
    crate::with_gtk_test(|| {
        let app = adw::Application::builder()
            .application_id("io.github.luis_gustavo_git_hub.Packlift.WindowsSettingsTest")
            .build();
        let window = adw::ApplicationWindow::new(&app);
        let panel = default_windows_options_settings(&window);
        assert!(panel.first_child().is_some());

        let groups = Rc::new(RefCell::new(Vec::<SearchGroup>::new()));
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let (group, group_index) = add_group(&page, &groups, "Runner defaults", "runner", false);
        let status = gtk::Label::new(Some("Ready"));
        let dirty = Rc::new(Cell::new(false));
        let (value, row, switch) = add_switch(
            &group,
            "Enable DXVK",
            None,
            SwitchSettings::new(&groups, group_index, false, false, &status, &dirty),
        );
        assert!(!switch.is_active());
        assert_eq!(row.subtitle().as_deref(), Some("Inherited · Off"));
        let inherit = find_button_with_tooltip(
            &row.clone().upcast(),
            tr("Use the inherited default for this option."),
        )
        .expect("inherit control");
        assert_eq!(inherit.icon_name().as_deref(), Some("edit-undo-symbolic"));
        assert!(inherit.label().is_none());

        switch.set_active(true);
        assert_eq!(value.get(), Some(true));
        assert_eq!(row.subtitle().as_deref(), Some("Custom for this app"));
    });
}
