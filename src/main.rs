// GTK 4.14 still exposes these legacy dialogs; keep them until the supported
// libadwaita baseline provides a replacement for the current UX.
#![allow(deprecated)]

mod flatpak_ui;
mod i18n;
mod operations_ui;
mod search_provider;
mod store_ui;
mod tray;
mod updates_ui;
mod windows_ui;

use adw::prelude::*;
use i18n::tr;
use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc, thread, time::Duration};

use packlift::{
    core::{Package, PackliftError, Result},
    installer::{windows_prefix_drive, Installer},
    system::{host_access_available, packlift_data_dir, with_cancellation_token, LogHandler},
    APP_ID,
};
use serde_json::Value;

fn show_host_access_dialog(parent: &adw::ApplicationWindow) {
    let command = format!("flatpak override --user --talk-name=org.freedesktop.Flatpak {APP_ID}");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let explanation = gtk::Label::new(Some(
        tr("Packlift needs to run commands on your Linux system to use Toolbx, install packages and open programs. This permission allows commands to run with your account's access. Copy and run the command in your terminal, then close all Packlift windows and reopen the app."),
    ));
    explanation.set_wrap(true);
    explanation.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    explanation.set_xalign(0.0);
    content.append(&explanation);
    let command_label = gtk::Label::new(Some(&command));
    command_label.add_css_class("monospace");
    command_label.set_wrap(true);
    command_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    command_label.set_xalign(0.0);
    command_label.set_selectable(true);
    content.append(&command_label);
    let copy = text_button(tr("Copy command"));
    copy.add_css_class("suggested-action");
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&command);
        button.set_label(tr("Command copied"));
        button.announce(
            tr("Command copied"),
            gtk::AccessibleAnnouncementPriority::Medium,
        );
    });
    show_editor(parent, tr("Allow access to your system"), &content, &copy);
}

// Banner headings are white. Cards have their own surface in both themes.
const CARD_TEXT_CSS: &str = "
    button.packlift-store-card { color: @card_fg_color; }
    button.packlift-store-card .dim-label { opacity: 0.8; }
";

fn main() -> glib::ExitCode {
    let background_updates = std::env::args().any(|argument| argument == "--background-updates");
    let app = adw::Application::builder()
        .application_id(if background_updates {
            "io.github.luis_gustavo_git_hub.Packlift.Background"
        } else {
            APP_ID
        })
        .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.add_main_option(
        "background-updates",
        glib::Char::from(0_u8),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Check and install updates in the background",
        None,
    );
    app.add_main_option(
        "launch-windows",
        glib::Char::from(0_u8),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "Launch a registered Windows program",
        Some("PROGRAM_ID"),
    );

    app.connect_startup(|_| {
        if let Some(display) = gtk::gdk::Display::default() {
            let css = gtk::CssProvider::new();
            css.load_from_data(&[
                "scrollbar.vertical { opacity: 0; }
                 .packlift-package-review-scroll scrollbar.vertical { opacity: 1; }
                 .packlift-home-hero { padding: 20px; border-radius: 16px; background-color: alpha(@accent_bg_color, 0.12); border: 1px solid alpha(@accent_bg_color, 0.25); }
                 .packlift-home-icon { color: @accent_color; padding: 10px; border-radius: 12px; background-color: alpha(@accent_bg_color, 0.15); }
                 .packlift-package-format { padding: 3px 10px; border-radius: 20px; color: @accent_color; background-color: alpha(@accent_bg_color, 0.13); font-weight: bold; }
                 .packlift-package-note { padding: 12px 14px; border-radius: 12px; background-color: @card_bg_color; }
                 .packlift-package-warning { background-color: alpha(@warning_bg_color, 0.12); border: 1px solid alpha(@warning_bg_color, 0.4); }
                 .packlift-package-success { background-color: alpha(@success_bg_color, 0.1); border: 1px solid alpha(@success_bg_color, 0.3); }
                 .packlift-package-detail { opacity: 0.85; }
                 .packlift-progress-window { background-color: @window_bg_color; border-radius: 12px; }
                 .packlift-progress { padding: 14px 16px; border-radius: 12px; background: @card_bg_color; }
                 .packlift-games-banner { padding: 20px; border-radius: 16px; color: white; background-image: linear-gradient(115deg, #6221aa, #063f78); }
                 .packlift-mobile-banner { padding: 20px; border-radius: 16px; color: white; background-image: linear-gradient(115deg, #123f8c, #70319b); }
                 .packlift-store-feature { padding: 20px 24px; border-radius: 18px; background-color: @card_bg_color; border: 1px solid alpha(@accent_bg_color, 0.23); }
                 .packlift-store-feature:hover, .packlift-store-feature:focus-visible { border-color: alpha(@accent_bg_color, 0.65); }
                 .packlift-store-preview { border-radius: 10px; box-shadow: 0 3px 12px alpha(black, 0.2); }
                 .packlift-addon-loading { padding: 18px; border-radius: 12px; background: @card_bg_color; border: 1px solid alpha(@borders, 0.55); }
                 .packlift-addon-row { padding: 12px 14px; }
                 .packlift-addon-metadata { font-size: 0.85em; opacity: 0.75; }
                 .packlift-addon-installed { padding: 6px 10px; border-radius: 99px; background: alpha(@success_color, 0.14); color: @success_color; font-weight: 600; }
                 button.packlift-scope-option { padding: 8px 10px; border-radius: 10px; background: alpha(@window_fg_color, 0.07); }
                 button.packlift-scope-option:hover, button.packlift-scope-option:focus-visible { background: alpha(@accent_bg_color, 0.19); }
                 .packlift-scope-icon { padding: 7px; border-radius: 8px; color: @accent_color; background: alpha(@accent_bg_color, 0.15); }
                 .packlift-store-detail-hero { padding: 18px 20px; border-radius: 16px; background-color: @card_bg_color; border: 1px solid alpha(@borders, 0.5); }
                 .packlift-store-facts { border-radius: 12px; background: @borders; }
                 .packlift-store-facts > flowboxchild { padding: 0; background: @card_bg_color; }
                 .packlift-store-fact-content { min-height: 102px; padding: 16px 10px; }
                 .packlift-store-fact-badge { padding: 7px 10px; border-radius: 99px; color: @accent_color; background: alpha(@accent_bg_color, 0.14); }
                 .packlift-store-fact-button > button { padding: 0; background: transparent; border-radius: 0; }
                 .packlift-store-fact-button > button:hover, .packlift-store-fact-button > button:checked { background: alpha(@window_fg_color, 0.07); }
                 .packlift-store-shot { border-radius: 10px; }
                 .packlift-store-release { padding: 16px; }
                 .packlift-store-info-card { padding: 16px; border-radius: 12px; background: @card_bg_color; }
                 .packlift-review-stars { color: #bd7802; }
                 .packlift-store-card-icon { border-radius: 12px; background: alpha(@window_fg_color, 0.045); border: 1px solid alpha(@borders, 0.45); }
                 button.packlift-store-card { padding: 12px; border-radius: 12px; background: @card_bg_color; border: 1px solid alpha(@borders, 0.55); }
                 button.packlift-showcase-card { padding: 14px; border-radius: 15px; border-color: alpha(@borders, 0.55); }
                 .packlift-showcase-card .heading { font-size: 1.12em; }
                 .packlift-update-module { padding: 18px; border-radius: 16px; background: @card_bg_color; border: 1px solid alpha(@borders, 0.6); }
                 .packlift-update-preferences { padding: 14px; border-radius: 12px; background: alpha(@window_fg_color, 0.045); }
                 .packlift-update-section { padding: 18px; border-radius: 14px; background: @card_bg_color; border: 1px solid alpha(@borders, 0.55); }
                 .packlift-update-flatpak { padding: 18px; border-radius: 16px; background-image: linear-gradient(135deg, alpha(#4a90d9, 0.18), alpha(@card_bg_color, 0.98) 62%); border: 1px solid alpha(#4a90d9, 0.42); }
                 .packlift-flatpak-update-icon { padding: 3px; border-radius: 11px; }
                 .packlift-library-sidebar { padding: 14px; border-radius: 0 12px 12px 0; background: alpha(@window_fg_color, 0.035); }
                 .packlift-library-count { padding: 3px 10px; border-radius: 99px; background: alpha(@accent_bg_color, 0.16); font-weight: bold; }
                 .packlift-library-sidebar list > row:selected { background: alpha(@accent_bg_color, 0.18); box-shadow: inset 3px 0 @accent_bg_color; color: @window_fg_color; }
                 .packlift-library-details { padding: 16px 22px; }
                 .packlift-library-facts { border-radius: 12px; background: @card_bg_color; border: 1px solid alpha(@borders, 0.6); }
                 .packlift-library-detail-hero { padding: 18px; border-radius: 14px; background-image: linear-gradient(120deg, alpha(@accent_bg_color, 0.16), alpha(@card_bg_color, 0.96) 70%); border: 1px solid alpha(@accent_bg_color, 0.24); }
                 .packlift-library-detail-row { padding: 12px 14px; border-radius: 9px; background: @card_bg_color; }
                 .packlift-update-hero { padding: 16px; border-radius: 14px; background-image: linear-gradient(115deg, alpha(@accent_bg_color, 0.24), alpha(@accent_bg_color, 0.08)); border: 1px solid alpha(@accent_bg_color, 0.34); }
                 .packlift-store-pagination { padding: 2px; border-radius: 99px; background: @card_bg_color; }
                 .packlift-store-pagination > button { min-width: 24px; min-height: 24px; padding: 0 4px; border-radius: 99px; }
                 .packlift-store-pagination > label { margin: 0 6px; }
                 button.packlift-store-category { padding: 12px; border: 0; border-radius: 12px; }
                 button.packlift-store-category:hover { border: 1px solid alpha(white, 0.42); }
                 box.packlift-store-category-icon-well { background: alpha(white, 0.18); border: 1px solid alpha(white, 0.20); border-radius: 12px; }
                 image.packlift-store-category-icon { color: inherit; }
                 image.packlift-category-loading { padding: 22px; border-radius: 24px; }
                 .packlift-store-category-create { color: white; background-image: linear-gradient(120deg, #a13eb2, #2858ae); }
                 .packlift-store-category-work { color: #23364d; background-image: linear-gradient(120deg, #fff0b9, #f4d97c); }
                 .packlift-store-category-play { color: white; background-image: linear-gradient(120deg, #f2a06f, #a832b8, #5333a3); }
                 .packlift-store-category-socialize { color: white; background-image: linear-gradient(120deg, #dc2477, #e86b66); }
                 .packlift-store-category-learn { color: white; background-image: linear-gradient(120deg, #29c778, #138a64); }
                 .packlift-store-category-develop { color: white; background-image: linear-gradient(120deg, #55545f, #393840); }
                 .packlift-store-tint .dim-label { opacity: 0.87; }
                 button.packlift-store-card:hover { background: mix(@card_bg_color, @window_fg_color, 0.07); border-color: alpha(@window_fg_color, 0.28); }
                 button.packlift-store-card:focus-visible { border-color: @accent_color; }",
                CARD_TEXT_CSS,
                &store_ui::app_color_styles(),
            ].concat());
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
    });
    let open_flatpak = gio::SimpleAction::new(
        "open-installed-flatpak",
        Some(&<(String, String)>::static_variant_type()),
    );
    let application = app.downgrade();
    open_flatpak.connect_activate(move |_, parameter| {
        let Some((scope, target)) = parameter.and_then(|value| value.get::<(String, String)>())
        else {
            return;
        };
        let Some(app) = application.upgrade() else {
            return;
        };
        let hold = app.hold();
        glib::MainContext::default().spawn_local(async move {
            let _hold = hold;
            let result = gio::spawn_blocking(move || {
                let manager = installer()?;
                let id = target.split('/').next().unwrap_or_default();
                let record = manager
                    .flatpak_app_installations(id)?
                    .into_iter()
                    .find(|record| {
                        record["flatpak_scope"].as_str() == Some(&scope)
                            && record["target"].as_str() == Some(&target)
                    })
                    .ok_or_else(|| {
                        PackliftError::Message(
                            tr("The selected Flatpak installation was no longer found.").into(),
                        )
                    })?;
                manager.launch(&record)
            })
            .await;
            if let Ok(Err(error)) = result {
                build_home(&app);
                if let Some(window) = app.active_window().and_downcast::<adw::ApplicationWindow>() {
                    show_error(&window, &error.to_string());
                }
            }
        });
    });
    app.add_action(&open_flatpak);
    if !background_updates {
        app.connect_startup(search_provider::register);
        app.connect_startup(|_| {
            glib::MainContext::default().spawn_local(async {
                let _ = gio::spawn_blocking(|| {
                    updates_ui::ensure_background_autostart();
                    Installer::new(Arc::new(|_| {}), None, None)?.recover_appimage_updates()
                })
                .await;
            });
        });
    }
    app.connect_activate(move |app| {
        if background_updates {
            updates_ui::run_background(app);
        } else {
            refresh_appearance();
            build_home(app);
        }
    });
    app.connect_command_line(|app, command_line| {
        let arguments = command_line
            .arguments()
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if let Some(id) = windows_launch_id_from_args(&arguments) {
            if let Err(error) = launch_windows_shortcut(&id) {
                eprintln!("{error}");
                return 1;
            }
            return 0;
        }

        let files = arguments
            .iter()
            .skip(1)
            .filter(|argument| !argument.starts_with('-'))
            .map(gio::File::for_commandline_arg)
            .collect::<Vec<_>>();
        if files.is_empty() {
            app.activate();
        } else {
            app.open(&files, "");
        }
        0
    });
    app.connect_open(|app, files, _hint| {
        refresh_appearance();
        for file in files {
            if let Some(path) = file.path() {
                open_package(app, &path);
            }
        }
    });
    app.run()
}

fn windows_launch_id_from_args(arguments: &[String]) -> Option<String> {
    let mut arguments = arguments.iter().skip(1);
    while let Some(argument) = arguments.next() {
        if let Some(id) = argument.strip_prefix("--launch-windows=") {
            if valid_windows_program_id(id) {
                return Some(id.to_owned());
            }
        } else if argument == "--launch-windows" {
            let id = arguments.next()?;
            if valid_windows_program_id(id) {
                return Some(id.clone());
            }
            return None;
        }
    }
    None
}

fn valid_windows_program_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn launch_windows_shortcut(id: &str) -> Result<()> {
    if !valid_windows_program_id(id) {
        return Err(PackliftError::Message(
            "The Windows program identifier is invalid.".into(),
        ));
    }
    let manager = installer()?;
    let record = manager
        .library_apps()?
        .into_iter()
        .find(|record| record["id"].as_str() == Some(id) && record["method"] == "wine")
        .ok_or_else(|| PackliftError::Message("The Windows program was not found.".into()))?;
    manager.launch(&record)
}

fn installer() -> Result<Installer> {
    let logger: LogHandler = Arc::new(|_| {});
    Installer::open(logger, None, None)
}

fn installer_with_output(logger: LogHandler) -> Result<Installer> {
    Installer::open(logger, None, None)
}

// A file-manager launch may reuse a long-running background instance.
// Recheck GNOME when the desktop portal did not already select dark mode.
fn desktop_scheme(value: &str) -> adw::ColorScheme {
    if value.trim().trim_matches('\'') == "prefer-dark" {
        adw::ColorScheme::PreferDark
    } else {
        adw::ColorScheme::Default
    }
}

fn refresh_appearance() {
    let style = adw::StyleManager::default();
    if style.is_dark() && style.color_scheme() == adw::ColorScheme::Default {
        return;
    }
    if !std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .any(|name| name.eq_ignore_ascii_case("gnome"))
    {
        return;
    }
    glib::MainContext::default().spawn_local(async move {
        let preference = gio::spawn_blocking(|| -> Result<String> {
            if !host_access_available() {
                return Err(PackliftError::HostAccessRequired);
            }
            let runner = packlift::system::Runner::new(None, Arc::new(|_| {}))?;
            runner.capture(
                &[
                    "gsettings".into(),
                    "get".into(),
                    "org.gnome.desktop.interface".into(),
                    "color-scheme".into(),
                ],
                false,
            )
        })
        .await;
        if let Ok(Ok(value)) = preference {
            style.set_color_scheme(desktop_scheme(&value));
        }
    });
}

fn configure_main_window(window: &adw::ApplicationWindow) {
    // Only set the initial size on creation or when leaving the installer.
    // Keep user resizing intact when switching between store and library.
    if window.width_request() < 820 {
        window.set_resizable(true);
        window.set_size_request(820, 520);
        window.set_default_size(1120, 760);
    }
}

fn build_home(app: &adw::Application) {
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }
    let window = adw::ApplicationWindow::new(app);
    window.set_title(Some("Packlift"));
    configure_main_window(&window);
    attach_package_drop_target(app, &window);
    present_startup(&window, host_access_available, {
        let app = app.clone();
        move |window, host_access| {
            if host_access {
                store_ui::show(&app, window);
            } else {
                render_home(&app, window);
            }
        }
    });
}

fn loading_screen(message: &str) -> (gtk::Box, gtk::Label) {
    let screen = gtk::Box::new(gtk::Orientation::Vertical, 20);
    screen.set_hexpand(true);
    screen.set_vexpand(true);
    screen.set_valign(gtk::Align::Center);
    screen.set_halign(gtk::Align::Center);
    let brand = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let bytes = glib::Bytes::from_static(include_bytes!(
        "../data/io.github.luis_gustavo_git_hub.Packlift.png"
    ));
    let logo = gtk::Image::from_icon_name(APP_ID);
    if let Ok(texture) = gtk::gdk::Texture::from_bytes(&bytes) {
        logo.set_paintable(Some(&texture));
    }
    logo.set_pixel_size(112);
    brand.append(&logo);
    let title = gtk::Label::new(Some(concat!(
        "Packlift ",
        env!("CARGO_PKG_VERSION_MAJOR"),
        ".",
        env!("CARGO_PKG_VERSION_MINOR")
    )));
    title.add_css_class("title-1");
    brand.append(&title);
    screen.append(&brand);
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_halign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(20, 20);
    spinner.add_css_class("accent");
    spinner.start();
    line.append(&spinner);
    let status = home_label(message, "dim-label");
    status.set_max_width_chars(38);
    line.append(&status);
    screen.append(&line);
    // Later searches use just the compact status line.
    screen.connect_unmap(move |_| brand.set_visible(false));
    (screen, status)
}

fn present_startup(
    window: &adw::ApplicationWindow,
    probe: impl FnOnce() -> bool + Send + 'static,
    ready: impl FnOnce(&adw::ApplicationWindow, bool) + 'static,
) {
    let (screen, _) = loading_screen(tr("Starting Packlift…"));
    window.set_content(Some(&screen));
    window.present();
    let window = window.downgrade();
    glib::MainContext::default().spawn_local(async move {
        let access = gio::spawn_blocking(probe).await.unwrap_or(false);
        if let Some(window) = window.upgrade() {
            // A desktop search or a dropped file may have navigated elsewhere.
            if window.is_visible()
                && window.content().as_ref() == Some(screen.upcast_ref::<gtk::Widget>())
            {
                ready(&window, access);
            }
        }
    });
}

#[cfg(test)]
#[test]
fn startup_presents_the_window_before_the_host_probe_completes() {
    with_gtk_test(|| {
        let window = adw::ApplicationWindow::builder().build();
        let (release, wait) = std::sync::mpsc::channel();
        let finished = Rc::new(std::cell::Cell::new(false));
        let result = finished.clone();
        let event_loop = glib::MainLoop::new(None, false);
        let done = event_loop.clone();
        present_startup(
            &window,
            move || wait.recv_timeout(Duration::from_secs(3)).is_ok(),
            move |_, access| {
                result.set(access);
                done.quit();
            },
        );
        assert!(window.is_visible());
        let screen = window.content().and_downcast::<gtk::Box>().unwrap();
        let brand = screen.first_child().unwrap();
        assert!(brand.is_visible());
        let version = env!("CARGO_PKG_VERSION");
        let metadata = include_str!("../data/io.github.luis_gustavo_git_hub.Packlift.metainfo.xml");
        assert!(metadata
            .split_once("<release version=\"")
            .unwrap()
            .1
            .starts_with(&format!("{version}\"")));
        assert_eq!(
            brand
                .last_child()
                .and_downcast::<gtk::Label>()
                .unwrap()
                .label(),
            format!(
                "Packlift {}.{}",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR")
            )
        );
        let logo = brand.first_child().and_downcast::<gtk::Image>().unwrap();
        assert!(logo.paintable().is_some());
        let line = screen.last_child().unwrap();
        assert!(line
            .first_child()
            .and_downcast::<gtk::Spinner>()
            .unwrap()
            .property::<bool>("spinning"));
        assert_eq!(
            line.last_child()
                .and_downcast::<gtk::Label>()
                .unwrap()
                .label(),
            tr("Starting Packlift…")
        );
        assert!(!finished.get());
        release.send(()).unwrap();
        let timeout = event_loop.clone();
        glib::timeout_add_local_once(Duration::from_secs(4), move || timeout.quit());
        event_loop.run();
        assert!(finished.get());
        window.close();
    });
}

fn attach_package_drop_target(app: &adw::Application, window: &adw::ApplicationWindow) {
    let target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    let app = app.clone();
    target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let files = files.files();
        if files.len() != 1 {
            return false;
        }
        let Some(file) = files.first() else {
            return false;
        };
        let Some(path) = file.path() else {
            return false;
        };
        open_package(&app, &path);
        true
    });
    window.add_controller(target);
}

fn render_home(app: &adw::Application, window: &adw::ApplicationWindow) {
    if window.has_css_class("packlift-package-window") {
        if let Some(parent) = window
            .transient_for()
            .and_downcast::<adw::ApplicationWindow>()
        {
            render_home(app, &parent);
            window.close();
            return;
        }
    }
    let app = app.clone();
    prepare_library(window, read_library(), move |window, records| {
        show_library_records(&app, window, records);
    });
}

async fn read_library() -> Result<Vec<Value>> {
    gio::spawn_blocking(|| installer().and_then(|manager| manager.library_apps()))
        .await
        .unwrap_or_else(|_| {
            Err(PackliftError::Message(
                tr("Could not load your library").into(),
            ))
        })
}

// Leave the current page in place until the first library frame is ready.
// Ignore late results if the user opened another page in the meantime.
fn prepare_library(
    window: &adw::ApplicationWindow,
    fetch: impl std::future::Future<Output = Result<Vec<Value>>> + 'static,
    ready: impl FnOnce(&adw::ApplicationWindow, Result<Vec<Value>>) + 'static,
) {
    let from_store = window.widget_name() == "packlift-store";
    if from_store && window.has_css_class("packlift-opening-library") {
        return;
    }
    if from_store {
        window.add_css_class("packlift-opening-library");
    }
    let previous = window.content().map(|page| page.downgrade());
    let name = window.widget_name();
    let owner = window.downgrade();
    glib::MainContext::default().spawn_local(async move {
        let records = fetch.await;
        let Some(window) = owner.upgrade() else {
            return;
        };
        if from_store {
            window.remove_css_class("packlift-opening-library");
        }
        if window.is_visible()
            && window.widget_name() == name
            && previous.as_ref().and_then(glib::WeakRef::upgrade) == window.content()
        {
            ready(&window, records);
        }
    });
}

fn show_library_records(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    records: Result<Vec<Value>>,
) {
    window.set_title(Some("Packlift"));
    window.set_widget_name("packlift-library");
    configure_main_window(window);
    let host_access = host_access_available();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(tr("Library"), "")));

    let (menu, popover, actions) = action_menu(tr("Packlift menu"), "open-menu-symbolic");
    let store = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("system-software-install-symbolic")
                .label(tr("Store"))
                .build(),
        )
        .build();
    let store_app = app.clone();
    let parent = window.downgrade();
    store.connect_clicked(move |_| {
        if let Some(parent) = parent.upgrade() {
            store_ui::show(&store_app, &parent);
        }
    });
    header.pack_start(&store);
    let library_app = app.clone();
    let parent = window.downgrade();
    add_menu_item(&popover, &actions, tr("Refresh library"), move || {
        if let Some(window) = parent.upgrade() {
            render_home(&library_app, &window);
        }
    });
    let parent = window.downgrade();
    add_menu_item(&popover, &actions, tr("Settings"), move || {
        if let Some(window) = parent.upgrade() {
            settings_dialog(&window);
        }
    });
    let parent = window.downgrade();
    add_menu_item(&popover, &actions, tr("View Packlift logs"), move || {
        if let Some(window) = parent.upgrade() {
            show_app_logs(&window);
        }
    });
    if host_access {
        let parent = window.downgrade();
        let app = app.clone();
        add_menu_item(
            &popover,
            &actions,
            tr("Clean unused environments…"),
            move || {
                let Some(window) = parent.upgrade() else {
                    return;
                };
                let app = app.clone();
                confirm_library_action(
                    &window,
                    tr("Clean unused environments?"),
                    tr("Packlift will remove containers it created that no installed program uses."),
                    tr("Clean"),
                    false,
                    move |window| {
                        run_job(&app, window, tr("Cleaning unused environments"), |logger| {
                            installer_with_output(logger)?
                                .clean_unused_environments()
                                .map(|_| None)
                        })
                    },
                );
            },
        );
    }
    header.pack_end(&menu);
    toolbar.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content.set_margin_top(8);
    content.set_margin_bottom(0);
    content.set_margin_start(0);
    content.set_margin_end(0);

    let open = gtk::Button::with_label(tr("Choose package…"));
    open.add_css_class("suggested-action");
    let parent = window.downgrade();
    let application = app.clone();
    open.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title(tr("Choose a package"))
            .build();
        let app = application.clone();
        let parent = window.downgrade();
        dialog.open(Some(&window), None::<&gio::Cancellable>, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    if let Some(window) = parent.upgrade() {
                        open_package_review(&app, Some(&window), &path);
                    }
                }
            }
        });
    });
    header.pack_start(&open);

    if !host_access && !cfg!(feature = "sandbox-only") {
        let access = adw::ActionRow::builder()
            .title(tr("Sandbox mode"))
            .subtitle(tr(
                "Enable system access to use Flatpak, Toolbx, Wine or Proton.",
            ))
            .build();
        access.add_css_class("card");
        access.add_prefix(&gtk::Image::from_icon_name("changes-prevent-symbolic"));
        let enable = text_button(tr("System access…"));
        enable.set_valign(gtk::Align::Center);
        let parent = window.downgrade();
        enable.connect_clicked(move |_| {
            if let Some(window) = parent.upgrade() {
                show_host_access_dialog(&window);
            }
        });
        access.add_suffix(&enable);
        let card = gtk::ListBox::new();
        card.set_selection_mode(gtk::SelectionMode::None);
        card.add_css_class("boxed-list");
        card.append(&access);
        content.append(&card);
    }

    let library = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let snapshot = Rc::new(RefCell::new(records.as_ref().ok().cloned()));
    populate_library(app, window, &library, records);
    let owner = window.downgrade();
    let application = app.clone();
    let first_map = std::cell::Cell::new(true);
    let busy = Rc::new(std::cell::Cell::new(false));
    library.connect_map(move |library| {
        if first_map.replace(false) || busy.replace(true) {
            return;
        }
        let busy = busy.clone();
        let snapshot = snapshot.clone();
        let application = application.clone();
        let owner = owner.clone();
        let target = library.downgrade();
        glib::MainContext::default().spawn_local(async move {
            let records = read_library().await;
            busy.set(false);
            let (Some(window), Some(library)) = (owner.upgrade(), target.upgrade()) else {
                return;
            };
            if records.is_ok() && snapshot.borrow().as_ref() == records.as_ref().ok() {
                return;
            }
            *snapshot.borrow_mut() = records.as_ref().ok().cloned();
            while let Some(child) = library.first_child() {
                library.remove(&child);
            }
            populate_library(&application, &window, &library, records);
        });
    });
    content.append(&library);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(&content)
        .build();
    toolbar.set_content(Some(&scroll));
    updates_ui::attach(&toolbar, &header, window);
    if host_access {
        store_ui::show_library(app, window, &toolbar);
    } else {
        window.set_content(Some(&toolbar));
    }
    store.grab_focus();
}

fn populate_library(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    library: &gtk::Box,
    records: Result<Vec<Value>>,
) {
    match records {
        Ok(records) if records.is_empty() => {
            library.append(&home_label(tr("Your library"), "title-2"));
            library.append(&library_status(
                "folder-symbolic",
                tr("Your library is empty"),
                tr("Choose a package above to add your first program or game."),
            ));
        }
        Ok(mut records) => {
            records
                .sort_by_cached_key(|record| record["name"].as_str().unwrap_or("").to_lowercase());
            let search = gtk::SearchEntry::new();
            search.set_placeholder_text(Some(tr("Search programs and games")));
            search.set_hexpand(true);
            let search_focus = search.downgrade();
            let split = gtk::Paned::new(gtk::Orientation::Horizontal);
            page_shortcut(&split, "<Control>f", move || {
                if let Some(search) = search_focus.upgrade() {
                    search.grab_focus();
                }
            });
            search.update_property(&[gtk::accessible::Property::Label(tr(
                "Search programs and games",
            ))]);
            let filters = gtk::Box::new(gtk::Orientation::Vertical, 8);
            filters.append(&search);
            let labels: Vec<_> = LIBRARY_FILTERS.iter().map(|(label, _)| tr(label)).collect();
            let scope = gtk::DropDown::from_strings(&labels);
            scope.update_property(&[gtk::accessible::Property::Label(tr("Filter by app type"))]);
            filters.append(&scope);
            let list = gtk::ListBox::new();
            list.set_selection_mode(gtk::SelectionMode::Single);
            list.add_css_class("boxed-list");
            let rows: Vec<_> = records
                .into_iter()
                .map(|record| {
                    let (row, row_icon) = library_row(&record);
                    let searchable = format!(
                        "{} {} {}",
                        row.title(),
                        record["flatpak_app_id"].as_str().unwrap_or_default(),
                        record["target"].as_str().unwrap_or_default()
                    )
                    .to_lowercase();
                    row.set_activatable(true);
                    list.append(&row);
                    (
                        row,
                        row_icon.downgrade(),
                        searchable,
                        Rc::new(RefCell::new(record)),
                    )
                })
                .collect();
            let rows = Rc::new(rows);
            let empty = library_status(
                "system-search-symbolic",
                tr("No matches"),
                tr("Try a different search or filter."),
            );
            let reset = text_button(tr("Clear filters"));
            reset.add_css_class("pill");
            reset.set_halign(gtk::Align::Center);
            let entry = search.downgrade();
            let dropdown = scope.downgrade();
            reset.connect_clicked(move |_| {
                if let (Some(entry), Some(dropdown)) = (entry.upgrade(), dropdown.upgrade()) {
                    entry.set_text("");
                    dropdown.set_selected(0);
                    entry.grab_focus();
                }
            });
            empty.set_child(Some(&reset));
            let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 10);
            sidebar.set_size_request(290, -1);
            sidebar.add_css_class("packlift-library-sidebar");
            let sidebar_title = home_label(tr("Applications"), "title-3");
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            sidebar_title.set_hexpand(true);
            heading.append(&sidebar_title);
            let count = home_label(&rows.len().to_string(), "packlift-library-count");
            heading.append(&count);
            sidebar.append(&heading);
            sidebar.append(&filters);
            let list_scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .vexpand(true)
                .child(&list)
                .build();
            sidebar.append(&list_scroll);

            let details = gtk::Box::new(gtk::Orientation::Vertical, 0);
            details.set_hexpand(true);
            details.set_vexpand(true);
            details.set_valign(gtk::Align::Start);
            details.add_css_class("packlift-library-details");
            split.set_start_child(Some(&sidebar));
            let detail_scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&details)
                .build();
            let panel = gtk::Stack::new();
            panel.add_named(&detail_scroll, Some("details"));
            panel.add_named(&empty, Some("empty"));
            split.set_end_child(Some(&panel));
            split.set_position(310);
            split.set_resize_start_child(false);
            split.set_shrink_start_child(false);
            split.set_vexpand(true);
            split.set_size_request(-1, 480);
            library.append(&split);

            let detail_target = details.downgrade();
            let detail_app = app.clone();
            let detail_window = window.downgrade();
            let selected_rows = rows
                .iter()
                .map(|(row, row_icon, _, record)| {
                    (row.downgrade(), row_icon.clone(), record.clone())
                })
                .collect::<Vec<_>>();
            let scroll = detail_scroll.downgrade();
            list.connect_row_selected(move |_, selected| {
                let Some(details) = detail_target.upgrade() else {
                    return;
                };
                while let Some(child) = details.first_child() {
                    details.remove(&child);
                }
                if let Some(scroll) = scroll.upgrade() {
                    scroll.vadjustment().set_value(0.0);
                }
                let Some(selected) = selected else {
                    return;
                };
                let index = selected.index();
                let Some((row, row_icon, record)) = usize::try_from(index)
                    .ok()
                    .and_then(|index| selected_rows.get(index))
                else {
                    return;
                };
                let Some(window) = detail_window.upgrade() else {
                    return;
                };
                let detail =
                    library_detail(record, row.clone(), row_icon.clone(), &detail_app, &window);
                let clamp = adw::Clamp::builder()
                    .maximum_size(1000)
                    .child(&detail)
                    .build();
                details.append(&clamp);
            });
            if let Some((first, _, _, _)) = rows.first() {
                list.select_row(Some(first));
            }

            let list_ref = list.downgrade();
            let panel = panel.downgrade();
            let update_filter = Rc::new(move |query: &str, scope: u32| {
                let Some(list) = list_ref.upgrade() else {
                    return;
                };
                let query = query.trim().to_lowercase();
                let filter = LIBRARY_FILTERS
                    .get(scope as usize)
                    .unwrap_or(&LIBRARY_FILTERS[0])
                    .1;
                let mut matches = 0;
                for (row, _, searchable, record) in rows.iter() {
                    let record = record.borrow();
                    let visible = (searchable.contains(&query)
                        || row
                            .subtitle()
                            .is_some_and(|subtitle| subtitle.to_lowercase().contains(&query)))
                        && filter(&record);
                    row.set_visible(visible);
                    matches += usize::from(visible);
                }
                let total = rows.len();
                let label = if matches == total {
                    total.to_string()
                } else {
                    format!("{matches} / {total}")
                };
                count.set_label(&label);
                if let Some(panel) = panel.upgrade() {
                    panel.set_visible_child_name(if matches == 0 { "empty" } else { "details" });
                }
                if !list.selected_row().is_some_and(|row| row.is_visible()) {
                    list.select_row(
                        rows.iter()
                            .find(|(row, _, _, _)| row.is_visible())
                            .map(|(row, _, _, _)| row.upcast_ref::<gtk::ListBoxRow>()),
                    );
                }
            });
            let search_filter = update_filter.clone();
            let scope_ref = scope.downgrade();
            search.connect_search_changed(move |entry| {
                search_filter(
                    &entry.text(),
                    scope_ref.upgrade().map_or(0, |scope| scope.selected()),
                );
            });
            let search = search.downgrade();
            scope.connect_selected_notify(move |scope| {
                if let Some(search) = search.upgrade() {
                    update_filter(&search.text(), scope.selected());
                }
            });
        }
        Err(error) => library.append(&library_status(
            "dialog-error-symbolic",
            tr("Could not load your library"),
            &error.to_string(),
        )),
    }
}

#[derive(Clone)]
struct PageReturn {
    content: gtk::Widget,
    title: Option<glib::GString>,
    name: glib::GString,
    focus: Option<gtk::Widget>,
}

impl PageReturn {
    fn capture(window: &adw::ApplicationWindow) -> Option<Self> {
        Some(Self {
            content: window.content()?,
            title: window.title(),
            name: window.widget_name(),
            focus: gtk::prelude::GtkWindowExt::focus(window),
        })
    }

    fn restore(&self, window: &adw::ApplicationWindow) {
        window.set_title(self.title.as_deref());
        window.set_widget_name(&self.name);
        window.set_content(Some(&self.content));
        if let Some(focus) = &self.focus {
            focus.grab_focus();
        }
    }
}

fn navigation_button(label: &str, icon: &str) -> gtk::Button {
    gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name(icon)
                .label(label)
                .build(),
        )
        .build()
}

fn page_shortcut(widget: &impl IsA<gtk::Widget>, accelerator: &str, activate: impl Fn() + 'static) {
    let Some(trigger) = gtk::ShortcutTrigger::parse_string(accelerator) else {
        return;
    };
    let controller = gtk::ShortcutController::new();
    controller.set_scope(gtk::ShortcutScope::Managed);
    controller.add_shortcut(gtk::Shortcut::new(
        Some(trigger),
        Some(gtk::CallbackAction::new(move |_, _| {
            activate();
            glib::Propagation::Stop
        })),
    ));
    widget.add_controller(controller);
}

fn page_navigation(
    toolbar: &adw::ToolbarView,
    header: &adw::HeaderBar,
    label: &str,
    icon: &str,
    back: impl Fn() + 'static,
) {
    let button = navigation_button(label, icon);
    header.pack_start(&button);
    let back = Rc::new(back);
    let shortcut = back.clone();
    page_shortcut(toolbar, "<Alt>Left", move || shortcut());
    button.connect_clicked(move |_| back());
}

fn back_to_previous(
    toolbar: &adw::ToolbarView,
    header: &adw::HeaderBar,
    window: &adw::ApplicationWindow,
) -> Option<PageReturn> {
    let previous = PageReturn::capture(window)?;
    let page = previous.clone();
    let window = window.downgrade();
    page_navigation(
        toolbar,
        header,
        tr("Back"),
        "go-previous-symbolic",
        move || {
            if let Some(window) = window.upgrade() {
                page.restore(&window);
            }
        },
    );
    Some(previous)
}

type LibraryFilter = (&'static str, fn(&Value) -> bool);

const LIBRARY_FILTERS: &[LibraryFilter] = &[
    ("All apps", |_| true),
    ("Flatpak apps", |app| app["method"] == "flatpak"),
    ("User Flatpaks", |app| {
        app["method"] == "flatpak" && app["flatpak_scope"].as_str().unwrap_or("user") == "user"
    }),
    ("System Flatpaks", |app| {
        app["method"] == "flatpak"
            && app["flatpak_scope"]
                .as_str()
                .is_some_and(|scope| scope != "user")
    }),
    ("Windows apps", |app| app["method"] == "wine"),
    ("Windows game shortcuts", |app| {
        app["method"] == "wine" && app["game_shortcut"] == true
    }),
    ("Wine", |app| {
        app["method"] == "wine" && app["runtime"] != "proton"
    }),
    ("Proton", |app| {
        app["method"] == "wine" && app["runtime"] == "proton"
    }),
    ("AppImages", is_appimage_record),
    ("Local Linux apps", |app| {
        app["method"] == "local" && !is_appimage_record(app)
    }),
    ("Native Linux packages", |app| app["method"] == "native"),
    ("Toolbx apps", |app| app["method"] == "toolbox"),
    ("Other apps", |app| app["method"] != "flatpak"),
];

fn is_appimage_record(record: &Value) -> bool {
    record["method"] == "local"
        && (record["managed_appimage"] == true
            || record["directory"]
                .as_str()
                .is_some_and(|directory| Path::new(directory).join("program.AppImage").is_file()))
}

fn home_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    if !class.is_empty() {
        label.add_css_class(class);
    }
    label
}

fn text_button(text: &str) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_justify(gtk::Justification::Center);
        label.set_max_width_chars(32);
    }
    button
}

fn library_status(icon: &str, title: &str, description: &str) -> adw::StatusPage {
    let status = adw::StatusPage::builder()
        .icon_name(icon)
        .title(title)
        .description(description)
        .build();
    status.add_css_class("compact");
    status.add_css_class("card");
    status
}

fn action_menu(label: &str, icon: &str) -> (gtk::MenuButton, gtk::Popover, gtk::Box) {
    let menu = gtk::MenuButton::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .build();
    menu.update_property(&[gtk::accessible::Property::Label(label)]);
    menu.add_css_class("flat");
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let popover = gtk::Popover::builder().child(&actions).build();
    menu.set_popover(Some(&popover));
    (menu, popover, actions)
}

fn add_menu_item(
    popover: &gtk::Popover,
    actions: &gtk::Box,
    label: &str,
    action: impl Fn() + 'static,
) {
    let item = text_button(label);
    item.add_css_class("flat");
    item.set_halign(gtk::Align::Fill);
    let popover = popover.downgrade();
    item.connect_clicked(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        action();
    });
    actions.append(&item);
}

fn library_subtitle(record: &Value) -> String {
    let game = record["game_shortcut"].as_bool() == Some(true);
    let method = record["method"].as_str().unwrap_or("local");
    let subtitle = match method {
        "wine" => {
            let kind = if game {
                tr("Game shortcut")
            } else {
                tr("Windows program")
            };
            format!("{kind} · {}", program_runtime_label(record))
        }
        "toolbox" => format!(
            "Toolbx · {}",
            record["container"]
                .as_str()
                .unwrap_or(tr("Container"))
                .trim_start_matches("flatapk-")
        ),
        "native" => tr("Installed on this system").into(),
        "flatpak" => flatpak_scope_label(record),
        _ if is_appimage_record(record) => tr("AppImage").into(),
        _ if record["sandbox_only"].as_bool() == Some(true) => tr("Sandbox application").into(),
        _ => tr("Local Linux application").into(),
    };
    match record["version"]
        .as_str()
        .filter(|version| !version.is_empty())
    {
        Some(version) => format!("{subtitle} · {version}"),
        None => subtitle,
    }
}

fn library_row(record: &Value) -> (adw::ActionRow, gtk::Image) {
    let name = record["name"].as_str().unwrap_or(tr("Program"));
    let subtitle = library_subtitle(record);
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(name)
        .subtitle(&subtitle)
        .title_lines(1)
        .subtitle_lines(2)
        .build();
    let icon = record_image(record, 42);
    row.add_prefix(&icon);

    (row, icon)
}

fn library_actions(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    settings: &Rc<RefCell<Value>>,
) -> gtk::Box {
    let record = settings.borrow();
    let name = record["name"].as_str().unwrap_or(tr("Program"));
    let game = record["game_shortcut"].as_bool() == Some(true);
    let method = record["method"].as_str().unwrap_or("local");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    if record["exports"][0]["argv"].is_array() {
        let launch = gtk::Button::with_label(tr("Open"));
        launch.set_valign(gtk::Align::Center);
        launch.update_property(&[gtk::accessible::Property::Label(
            &tr("Open {name}").replace("{name}", name),
        )]);
        let record = settings.clone();
        let parent = window.downgrade();
        launch.connect_clicked(move |button| {
            button.set_sensitive(false);
            let (sender, receiver) = std::sync::mpsc::channel();
            let record = record.borrow().clone();
            thread::spawn(move || {
                let _ = sender.send(installer().and_then(|manager| manager.launch(&record)));
            });
            let button = button.downgrade();
            let parent = parent.clone();
            glib::timeout_add_local(Duration::from_millis(100), move || {
                let result = match receiver.try_recv() {
                    Ok(result) => result,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        return glib::ControlFlow::Continue
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(
                        PackliftError::Message(tr("Could not start the program.").into()),
                    ),
                };
                if let Some(button) = button.upgrade() {
                    button.set_sensitive(true);
                }
                if let (Err(error), Some(window)) = (result, parent.upgrade()) {
                    show_error(&window, &error.to_string());
                }
                glib::ControlFlow::Break
            });
        });
        launch.add_css_class("suggested-action");
        buttons.append(&launch);
    }

    if game && method == "wine" {
        if let Some(prefix) =
            packlift::installer::registered_windows_prefix(&packlift_data_dir(), &record)
        {
            buttons.append(&prefix_path_button_with_label(
                window,
                prefix,
                tr("Open game prefix"),
            ));
        }
    }

    let (remove, detail) = match (game, method) {
        (true, _) => (
            tr("Remove shortcut"),
            tr("The game files will stay in their original folder.").into(),
        ),
        (_, "flatpak") => (
            tr("Uninstall"),
            tr("You are removing this installation ({scope}).")
                .replace("{scope}", &flatpak_scope_label(&record)),
        ),
        (_, "wine") if record["private_setup_prefix"] == true => (
            tr("Remove from Packlift"),
            tr("The private prefix, including saves and settings, will stay on disk.").into(),
        ),
        (_, "wine") => (
            tr("Remove from Packlift"),
            tr("This removes the program's library entry, shortcut and managed installation files.").into(),
        ),
        _ => (
            tr("Uninstall"),
            tr("This removes the installed program and its shortcuts.").into(),
        ),
    };
    let uninstall = gtk::Button::with_label(remove);
    uninstall.add_css_class("destructive-action");
    uninstall.set_valign(gtk::Align::Center);
    let name = name.to_owned();
    let record = record.clone();
    let app = app.clone();
    let parent = window.downgrade();
    uninstall.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let record = record.clone();
        let app = app.clone();
        let dialog = library_action_dialog(
            &window,
            &format!("{remove}: {name}?"),
            &detail,
            remove,
            true,
        );
        let delete_data = if record["method"] == "flatpak" {
            let (row, check) = flatpak_delete_data_option();
            if let Ok(area) = dialog.message_area().downcast::<gtk::Box>() {
                area.append(&row);
            }
            Some(check)
        } else if record["method"] == "wine" && record["game_shortcut"] == true {
            let data = packlift_data_dir();
            let prefixes = ["wine", "proton"]
                .into_iter()
                .filter_map(|runtime| {
                    let mut scoped = record.clone();
                    scoped["runtime"] = serde_json::json!(runtime);
                    packlift::installer::registered_windows_prefix(&data, &scoped)
                })
                .filter(|prefix| prefix.is_dir())
                .collect::<Vec<_>>();
            (!prefixes.is_empty()).then(|| {
                let label = tr("Also delete the private prefixes, including saves and settings");
                let check = gtk::CheckButton::new();
                let text = home_label(label, "");
                check.set_child(Some(&text));
                check.update_property(&[gtk::accessible::Property::Label(label)]);
                if let Ok(area) = dialog.message_area().downcast::<gtk::Box>() {
                    area.append(&check);
                    let size = home_label(tr("Measuring prefix size…"), "dim-label");
                    area.append(&size);
                    let size = size.downgrade();
                    let prefixes_for_size = prefixes.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let result = gio::spawn_blocking(move || {
                            prefixes_for_size.iter().try_fold(0u64, |total, prefix| {
                                packlift::installer::directory_file_bytes(prefix)
                                    .map(|bytes| total.saturating_add(bytes))
                            })
                        })
                        .await;
                        if let Some(size) = size.upgrade() {
                            match result {
                                Ok(Ok(bytes)) => size.set_text(
                                    &tr("Prefix size: {size}")
                                        .replace("{size}", &human_size(bytes)),
                                ),
                                _ => size.set_text(tr("Prefix size unavailable.")),
                            }
                        }
                    });
                }
                check
            })
        } else {
            None
        };
        let parent = window.downgrade();
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response != gtk::ResponseType::Accept {
                return;
            }
            let Some(window) = parent.upgrade() else {
                return;
            };
            let record = record.clone();
            let delete_data = delete_data
                .as_ref()
                .is_some_and(gtk::CheckButton::is_active);
            run_job(
                &app,
                &window,
                &format!(
                    "{} · {}",
                    tr("Removing from your library"),
                    record["name"].as_str().unwrap_or(tr("Program"))
                ),
                move |logger| {
                    let manager = installer_with_output(logger)?;
                    if record["method"] == "wine" && record["game_shortcut"] == true {
                        manager.uninstall_game_with_prefix(&record, delete_data)?;
                    } else if delete_data {
                        manager.uninstall_removing_data(&record)?;
                    } else {
                        manager.uninstall(&record)?;
                    }
                    Ok(None)
                },
            );
        });
        dialog.present();
    });
    buttons.append(&uninstall);
    buttons
}

fn library_detail(
    current: &Rc<RefCell<Value>>,
    row: glib::WeakRef<adw::ActionRow>,
    row_icon: glib::WeakRef<gtk::Image>,
    app: &adw::Application,
    window: &adw::ApplicationWindow,
) -> gtk::Box {
    let record = current.borrow();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    content.add_css_class("packlift-library-detail-content");
    content.set_hexpand(true);

    let name = record["name"].as_str().unwrap_or(tr("Program"));
    let method = record["method"].as_str().unwrap_or("local");
    let game = record["game_shortcut"].as_bool() == Some(true);
    let description = match method {
        "flatpak" => flatpak_scope_label(&record),
        "wine" if game => tr("Game shortcut").to_owned(),
        "wine" => tr("Windows program").to_owned(),
        "toolbox" => tr("Toolbx container").to_owned(),
        "native" => tr("Installed on this system").to_owned(),
        _ if is_appimage_record(&record) => tr("AppImage").to_owned(),
        _ if record["sandbox_only"].as_bool() == Some(true) => tr("Sandbox application").to_owned(),
        _ => tr("Local Linux application").to_owned(),
    };

    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    hero.add_css_class("packlift-library-detail-hero");
    hero.set_valign(gtk::Align::Center);
    let icon = record_image(&record, 92);
    let detail_icon = icon.downgrade();
    icon.set_valign(gtk::Align::Center);
    hero.append(&icon);
    let identity = gtk::Box::new(gtk::Orientation::Vertical, 8);
    identity.set_valign(gtk::Align::Center);
    identity.set_hexpand(true);
    identity.append(&home_label(name, "title-1"));
    identity.append(&home_label(&description, "dim-label"));
    identity.append(&library_actions(app, window, current));
    hero.append(&identity);
    content.append(&hero);

    let facts = gtk::Box::new(gtk::Orientation::Vertical, 0);
    facts.add_css_class("packlift-library-facts");
    let fields = [
        (
            tr("Application ID"),
            record["flatpak_app_id"]
                .as_str()
                .or_else(|| record["id"].as_str()),
        ),
        (tr("Version"), record["version"].as_str()),
        (tr("Architecture"), record["architecture"].as_str()),
        (tr("Installed target"), record["target"].as_str()),
    ];
    for (label, value) in fields {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            continue;
        };
        if facts.first_child().is_some() {
            facts.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        facts.append(&library_detail_row(label, value));
    }
    if facts.first_child().is_some() {
        content.append(&home_label(tr("Details"), "title-3"));
        content.append(&facts);
    }

    for section in
        library_permissions_widgets(method, || flatpak_ui::editor(window, &record).upcast())
    {
        content.append(&section);
    }

    content.append(&home_label(tr("Settings"), "title-3"));
    let settings = gtk::Box::new(gtk::Orientation::Vertical, 10);
    settings.add_css_class("packlift-library-detail-row");
    match method {
        "wine" => {
            settings.remove_css_class("packlift-library-detail-row");
            let current = current.clone();
            settings.append(&windows_ui::launch_settings(
                window,
                &record,
                move |record| {
                    if let Some(row) = row.upgrade() {
                        row.set_subtitle(&library_subtitle(&record));
                    }
                    *current.borrow_mut() = record;
                },
            ));
        }
        "local"
            if record["id"]
                .as_str()
                .and_then(|_| {
                    packlift::installer::managed_appimage_path_for_record(
                        &packlift_data_dir(),
                        &record,
                    )
                    .filter(|path| path.is_file())
                })
                .is_some() =>
        {
            if let Some(id) = record["id"].as_str() {
                settings.append(&menu_shortcut_repair(
                    id,
                    current.clone(),
                    detail_icon.clone(),
                    row_icon,
                    true,
                ));
            }
            let current = current.clone();
            settings.append(&updates_ui::appimage_settings(
                window,
                &record,
                move |record| {
                    *current.borrow_mut() = record;
                },
            ));
        }
        "toolbox" => {
            let container = record["container"]
                .as_str()
                .unwrap_or(tr("Container"))
                .trim_start_matches("flatapk-");
            settings.append(&library_detail_row(tr("Container"), container));
        }
        "flatpak" => {
            settings.append(&home_label(
                tr("Installation scope and updates are handled by Flatpak."),
                "dim-label",
            ));
        }
        "local" if record["sandbox_only"] != true => {
            if let Some(id) = record["id"].as_str() {
                settings.append(&menu_shortcut_repair(
                    id,
                    current.clone(),
                    detail_icon.clone(),
                    row_icon,
                    false,
                ));
            }
        }
        _ => {
            settings.append(&home_label(
                tr("This app has no additional settings in Packlift."),
                "dim-label",
            ));
        }
    }
    content.append(&settings);
    content
}

fn library_permissions_widgets(
    method: &str,
    flatpak_editor: impl FnOnce() -> gtk::Widget,
) -> Vec<gtk::Widget> {
    if method == "wine" {
        return Vec::new();
    }

    let mut widgets = vec![home_label(tr("Permissions"), "title-3").upcast()];
    if method == "flatpak" {
        widgets.push(flatpak_editor());
    } else {
        let permissions = home_label(
            tr("Packlift does not manage permissions for this installation type."),
            "dim-label",
        );
        permissions.add_css_class("packlift-library-detail-row");
        widgets.push(permissions.upcast());
    }
    widgets
}

fn menu_shortcut_repair(
    id: &str,
    current: Rc<RefCell<Value>>,
    detail_icon: glib::WeakRef<gtk::Image>,
    row_icon: glib::WeakRef<gtk::Image>,
    regenerate: bool,
) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let button = text_button(if regenerate {
        tr("Regenerate icon")
    } else {
        tr("Repair menu shortcut")
    });
    button.set_halign(gtk::Align::Start);
    let status = home_label("", "dim-label");
    status.set_visible(false);
    let app_id = id.to_owned();
    let status_ref = status.downgrade();
    let current_ref = Rc::downgrade(&current);
    button.connect_clicked(move |button| {
        if let Some(status) = status_ref.upgrade() {
            status.set_visible(regenerate);
            if regenerate {
                status.set_label(tr("Regenerating icon…"));
            }
        }
        button.set_sensitive(false);
        let button = button.downgrade();
        let status_ref = status_ref.clone();
        let current_ref = current_ref.clone();
        let detail_icon = detail_icon.clone();
        let row_icon = row_icon.clone();
        let app_id = app_id.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                installer().and_then(|manager| {
                    if regenerate {
                        manager
                            .regenerate_appimage_icon(&app_id)
                            .inspect_err(|error| {
                                manager
                                    .runner
                                    .write(&format!("AppImage icon regeneration failed: {error}"));
                            })
                    } else {
                        manager.repair_local_menu_shortcut(&app_id)
                    }
                })
            })
            .await;
            if let Some(button) = button.upgrade() {
                button.set_sensitive(true);
            }
            let message = match result {
                Ok(Ok(record)) => {
                    if let Some(current) = current_ref.upgrade() {
                        *current.borrow_mut() = record.clone();
                    }
                    for image in [detail_icon.upgrade(), row_icon.upgrade()]
                        .into_iter()
                        .flatten()
                    {
                        refresh_library_icon(&image, &record);
                    }
                    if regenerate {
                        tr("Icon regenerated.")
                    } else {
                        tr("Menu shortcut updated.")
                    }
                    .to_owned()
                }
                Ok(Err(error)) => error.to_string(),
                Err(_) => tr("Could not update the menu shortcut.").to_owned(),
            };
            if let Some(status) = status_ref.upgrade() {
                status.set_label(&message);
                status.set_visible(true);
            }
        });
    });
    content.append(&button);
    content.append(&status);
    content
}

fn library_detail_row(label: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.set_margin_top(10);
    row.set_margin_bottom(10);
    row.set_margin_start(14);
    row.set_margin_end(14);
    let key = home_label(label, "dim-label");
    key.set_size_request(130, -1);
    key.set_valign(gtk::Align::Start);
    let value = home_label(value, "");
    value.set_selectable(true);
    value.set_hexpand(true);
    row.append(&key);
    row.append(&value);
    row
}

fn flatpak_delete_data_option() -> (gtk::Box, gtk::CheckButton) {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let check = gtk::CheckButton::new();
    check.set_child(Some(&home_label(tr("Delete app data"), "heading")));
    row.append(&check);
    let note = home_label(
        tr("This permanently deletes saved data and settings for this app in your account, including data shared with other installations of the same app."),
        "dim-label",
    );
    note.set_max_width_chars(46);
    note.set_visible(false);
    row.append(&note);
    check.connect_toggled(move |check| note.set_visible(check.is_active()));
    (row, check)
}

fn flatpak_scope_label(record: &Value) -> String {
    match record["flatpak_scope"].as_str() {
        Some("system") => tr("System Flatpak").into(),
        Some(scope) if scope.starts_with("system (") => {
            format!("{} · {}", tr("System Flatpak"), &scope["system ".len()..])
        }
        _ => tr("Flatpak for your account").into(),
    }
}

fn confirm_library_action(
    window: &adw::ApplicationWindow,
    title: &str,
    description: &str,
    label: &str,
    destructive: bool,
    action: impl Fn(&adw::ApplicationWindow) + 'static,
) {
    let dialog = library_action_dialog(window, title, description, label, destructive);
    let parent = window.downgrade();
    dialog.connect_response(move |dialog, response| {
        dialog.close();
        if response == gtk::ResponseType::Accept {
            if let Some(window) = parent.upgrade() {
                action(&window);
            }
        }
    });
    dialog.present();
}

fn library_action_dialog(
    window: &adw::ApplicationWindow,
    title: &str,
    description: &str,
    label: &str,
    destructive: bool,
) -> gtk::MessageDialog {
    let dialog = gtk::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .text(title)
        .secondary_text(description)
        .build();
    dialog.add_button(tr("Cancel"), gtk::ResponseType::Cancel);
    let accept = dialog.add_button(label, gtk::ResponseType::Accept);
    if destructive {
        accept.add_css_class("destructive-action");
    }
    dialog.set_default_response(gtk::ResponseType::Cancel);
    dialog
}

fn program_runtime_label(record: &Value) -> String {
    if record["runtime"] != "proton" {
        return "Wine".into();
    }
    record["proton_path"]
        .as_str()
        .and_then(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| tr("GE-Proton (automatic)").into())
}

fn open_package(app: &adw::Application, path: &Path) {
    let parent = app
        .active_window()
        .and_downcast::<adw::ApplicationWindow>()
        .filter(|window| {
            window.widget_name() == "packlift-library" || window.widget_name() == "packlift-store"
        })
        .filter(|window| !window.has_css_class("packlift-running-job"));
    open_package_review(app, parent.as_ref(), path);
}

fn open_package_review(
    app: &adw::Application,
    parent: Option<&adw::ApplicationWindow>,
    path: &Path,
) {
    let window = package_review_window(app);
    if let Some(parent) = parent {
        window.add_css_class("packlift-package-window");
        window.set_transient_for(Some(parent));
        window.connect_close_request(|window| {
            if let Some(parent) = window.transient_for() {
                parent.present();
            }
            glib::Propagation::Proceed
        });
    }
    review_package(app, &window, path);
}

fn package_review_window(app: &adw::Application) -> adw::ApplicationWindow {
    let window = adw::ApplicationWindow::new(app);
    window.set_default_size(640, 480);
    window.set_resizable(false);
    window
}

fn package_review_scroll(body: &gtk::Box) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    scroll.add_css_class("packlift-package-review-scroll");
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_overlay_scrolling(false);
    scroll.set_child(Some(body));
    scroll
}

fn clear_package_review_body(body: &gtk::Box) {
    while let Some(child) = body.first_child() {
        body.remove(&child);
    }
}

fn review_package(app: &adw::Application, window: &adw::ApplicationWindow, path: &Path) {
    let cancellation = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let close_cancellation = cancellation.clone();
    window.connect_close_request(move |_| {
        close_cancellation.store(true, std::sync::atomic::Ordering::Relaxed);
        glib::Propagation::Proceed
    });
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(tr("Review package"), "")));
    if window.transient_for().is_some() {
        let review = window.downgrade();
        page_navigation(
            &toolbar,
            &header,
            tr("Back"),
            "go-previous-symbolic",
            move || {
                if let Some(window) = review.upgrade() {
                    window.close();
                }
            },
        );
    }
    toolbar.add_top_bar(&header);
    toolbar.set_bottom_bar_style(adw::ToolbarStyle::RaisedBorder);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(16);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);
    let loading = gtk::Box::new(gtk::Orientation::Vertical, 12);
    loading.set_halign(gtk::Align::Center);
    loading.set_valign(gtk::Align::Center);
    loading.set_vexpand(true);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(32, 32);
    spinner.start();
    loading.append(&spinner);
    let status = home_label(tr("Analyzing package…"), "title-3");
    status.set_xalign(0.5);
    loading.append(&status);
    let explanation = home_label(
        tr("Reading package metadata and calculating its checksum."),
        "dim-label",
    );
    explanation.set_xalign(0.5);
    explanation.set_max_width_chars(46);
    loading.append(&explanation);
    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    progress.update_property(&[gtk::accessible::Property::Label(tr(
        "Package analysis progress",
    ))]);
    progress.set_text(Some(tr("Calculating checksum…")));
    loading.append(&progress);
    let cancel = text_button(tr("Cancel analysis"));
    let cancel_cancellation = cancellation.clone();
    let cancel_window = window.downgrade();
    cancel.connect_clicked(move |_| {
        cancel_cancellation.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(window) = cancel_window.upgrade() {
            window.close();
        }
    });
    loading.append(&cancel);
    body.append(&loading);

    let scroll = package_review_scroll(&body);
    toolbar.set_content(Some(&scroll));
    operations_ui::attach_button(&header);
    window.set_widget_name("packlift-package-review");
    window.set_title(Some(tr("Review package")));
    window.set_content(Some(&toolbar));
    window.present();

    let path = path.to_path_buf();
    let probe_path = path.clone();
    let app = app.clone();
    let owner = window.downgrade();
    let target = body.downgrade();
    let view = toolbar.downgrade();
    let completed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let total = Arc::new(std::sync::atomic::AtomicU64::new(
        std::fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    ));
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let progress_view = progress.downgrade();
    let progress_completed = completed.clone();
    let progress_total = total.clone();
    let progress_finished = finished.clone();
    glib::timeout_add_local(Duration::from_millis(120), move || {
        if progress_finished.load(std::sync::atomic::Ordering::Relaxed) {
            return glib::ControlFlow::Break;
        }
        if let Some(progress) = progress_view.upgrade() {
            let done = progress_completed.load(std::sync::atomic::Ordering::Relaxed);
            let size = progress_total.load(std::sync::atomic::Ordering::Relaxed);
            if size > 0 {
                progress.set_fraction((done as f64 / size as f64).clamp(0.0, 1.0));
                progress.set_text(Some(&format!(
                    "{} / {}",
                    human_size(done),
                    human_size(size)
                )));
            }
        }
        glib::ControlFlow::Continue
    });
    let worker_cancellation = cancellation.clone();
    glib::MainContext::default().spawn_local(async move {
        let result = gio::spawn_blocking(move || {
            with_cancellation_token(worker_cancellation, || {
                installer().and_then(|manager| {
                    manager.probe_with_progress(&probe_path, |done, size| {
                        completed.store(done, std::sync::atomic::Ordering::Relaxed);
                        total.store(size, std::sync::atomic::Ordering::Relaxed);
                    })
                })
            })
        })
        .await
        .unwrap_or_else(|_| {
            Err(PackliftError::Message(
                tr("The package could not be analyzed.").into(),
            ))
        });
        finished.store(true, std::sync::atomic::Ordering::Relaxed);
        if cancellation.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let (Some(window), Some(body), Some(toolbar)) =
            (owner.upgrade(), target.upgrade(), view.upgrade())
        else {
            return;
        };
        clear_package_review_body(&body);
        populate_package_review(&app, &window, &path, &body, &toolbar, result);
    });
}

fn populate_package_review(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    path: &Path,
    body: &gtk::Box,
    toolbar: &adw::ToolbarView,
    result: Result<(Package, packlift::core::Plan)>,
) {
    match result {
        Ok((package, plan)) => {
            body.append(&package_identity(&package, path));

            let options = gtk::ListBox::new();
            options.set_selection_mode(gtk::SelectionMode::None);
            options.add_css_class("boxed-list");
            let ambiguous_rpm = package.kind == "rpm" && package.rpm_family.is_empty();
            let destination = match plan.method.as_str() {
                "wine" => tr("Windows compatibility environment").to_owned(),
                "native" => tr("This Linux system").to_owned(),
                "flatpak" => tr("Flatpak for your account").to_owned(),
                "toolbox" if ambiguous_rpm => tr("A Toolbx container").to_owned(),
                "toolbox" => format!("Toolbx · {}", plan.family),
                _ if !host_access_available() => tr("Packlift sandbox").to_owned(),
                _ => tr("Packlift library").to_owned(),
            };
            let target = adw::ActionRow::builder()
                .title(tr("Installation destination"))
                .use_markup(false)
                .subtitle(&destination)
                .build();
            target.add_prefix(&gtk::Image::from_icon_name(match plan.method.as_str() {
                "flatpak" => "avatar-default-symbolic",
                "native" => "computer-symbolic",
                "toolbox" => "package-x-generic-symbolic",
                _ => "drive-harddisk-symbolic",
            }));
            options.append(&target);

            let source = adw::ExpanderRow::builder()
                .title(tr("Package file"))
                .use_markup(false)
                .subtitle_lines(1)
                .subtitle(
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .as_ref(),
                )
                .build();
            source.add_prefix(&gtk::Image::from_icon_name("text-x-generic-symbolic"));
            let full_path = home_label(&path.to_string_lossy(), "dim-label");
            full_path.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            full_path.set_selectable(true);
            full_path.set_margin_start(14);
            full_path.set_margin_end(14);
            full_path.set_margin_top(10);
            full_path.set_margin_bottom(10);
            source.add_row(&full_path);
            options.append(&source);
            let include_binary_siblings = adw::SwitchRow::builder()
                .title(tr("Include nearby files"))
                .subtitle(tr(
                    "Copy files beside this executable only if the program needs them (up to 512 MiB).",
                ))
                .visible(package.kind == "binary")
                .build();
            options.append(&include_binary_siblings);
            if package.kind == "flatpakref" && !package.description.is_empty() {
                let repository = adw::ActionRow::builder()
                    .title(tr("Flatpak repository"))
                    .use_markup(false)
                    .subtitle_lines(2)
                    .subtitle(&package.description)
                    .build();
                options.append(&repository);
            }
            body.append(&options);

            let runtime = gtk::DropDown::from_strings(&["Wine", tr("GE-Proton (automatic)")]);
            if ["exe", "setup", "msi"].contains(&package.kind.as_str()) {
                if installer()
                    .map(|m| m.preferences().0 == "proton")
                    .unwrap_or(false)
                {
                    runtime.set_selected(1);
                }
                let choice = adw::ActionRow::builder()
                    .title(tr("Windows runtime"))
                    .build();
                runtime.update_property(&[gtk::accessible::Property::Label(tr("Windows runtime"))]);
                runtime.set_valign(gtk::Align::Center);
                choice.add_suffix(&runtime);
                choice.set_activatable_widget(Some(&runtime));
                options.insert(&choice, 1);
            }

            let libraries = adw::SwitchRow::builder()
                .title(tr("Install missing libraries"))
                .subtitle(tr("Search the container repositories for dependencies."))
                .build();
            if plan.method == "toolbox" {
                libraries.set_active(true);
                options.insert(&libraries, 1);
            }
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            actions.set_halign(gtk::Align::End);
            actions.set_margin_start(16);
            actions.set_margin_end(16);
            actions.set_margin_top(12);
            actions.set_margin_bottom(12);
            let cancel = text_button(tr("Cancel"));
            let weak_window = window.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(window) = weak_window.upgrade() {
                    window.close();
                }
            });
            actions.append(&cancel);
            let rpm_target = gtk::DropDown::from_strings(&["Fedora", "openSUSE"]);
            let choose_target = ambiguous_rpm;
            if choose_target {
                let distribution = adw::ActionRow::builder()
                    .title(tr("RPM distribution"))
                    .build();
                rpm_target
                    .update_property(&[gtk::accessible::Property::Label(tr("RPM distribution"))]);
                rpm_target.set_valign(gtk::Align::Center);
                distribution.add_suffix(&rpm_target);
                distribution.set_activatable_widget(Some(&rpm_target));
                options.insert(&distribution, 1);
            }
            let verified = package.signature == "verified";
            body.append(&package_note(
                if verified {
                    "emblem-ok-symbolic"
                } else {
                    "dialog-warning-symbolic"
                },
                if verified {
                    tr("Signature verified")
                } else {
                    tr("Unverified signature")
                },
                if verified {
                    tr("Signed with a trusted key.")
                } else {
                    tr("Install only if you trust the source of this file.")
                },
                if verified { "success" } else { "warning" },
            ));
            if plan.method == "wine" {
                body.append(&package_note(
                    "dialog-information-symbolic",
                    tr("Home folder access"),
                    tr("Windows programs can access files in your home folder."),
                    "dim-label",
                ));
            }
            let setup = if plan.method == "toolbox" {
                installer().and_then(|m| m.container_setup())
            } else {
                Ok(None)
            };
            let install = text_button(if matches!(&setup, Ok(Some(_))) {
                tr("Set up and install")
            } else if package.kind == "exe" {
                tr("Continue")
            } else {
                tr("Install")
            });
            match &setup {
                Ok(Some(args)) => {
                    let mut summary = tr("Authorize this host setup command: {command}")
                        .replace("{command}", &args.join(" "));
                    if matches!(args[0].as_str(), "rpm-ostree" | "transactional-update") {
                        summary.push(' ');
                        summary.push_str(tr("Restart required."));
                    }
                    body.append(&package_note(
                        "dialog-information-symbolic",
                        tr("Toolbx setup"),
                        &summary,
                        "dim-label",
                    ));
                }
                Err(error) => {
                    body.append(&notice_row(
                        "dialog-warning-symbolic",
                        &error.to_string(),
                        "warning",
                    ));
                    install.set_sensitive(false);
                }
                _ => {}
            }
            let progress = gtk::Box::new(gtk::Orientation::Vertical, 7);
            progress.add_css_class("packlift-progress");
            progress.set_visible(false);
            progress.set_margin_start(16);
            progress.set_margin_end(16);
            progress.set_margin_top(10);
            toolbar.add_bottom_bar(&progress);
            let install_button = install.downgrade();
            progress.connect_visible_notify(move |progress| {
                if let Some(install) = install_button.upgrade() {
                    install.set_sensitive(!progress.is_visible());
                }
            });
            let progress = progress.downgrade();
            let setup = setup.ok().flatten();
            install.add_css_class("suggested-action");
            let app = app.clone();
            let package = package.clone();
            let include_binary_siblings = include_binary_siblings.downgrade();
            let kind = package.kind.clone();
            let selected_runtime = runtime.clone();
            let weak_window = window.downgrade();
            install.connect_clicked(move |_| {
                let runtime = if selected_runtime.selected() == 1 {
                    "proton"
                } else {
                    "wine"
                }
                .to_owned();
                if kind == "exe" {
                    if let Some(window) = weak_window.upgrade() {
                        choose_windows_action(&app, &window, &package, &runtime);
                    }
                } else if let (Some(window), Some(progress)) =
                    (weak_window.upgrade(), progress.upgrade())
                {
                    let setup = setup.clone();
                    let mut package = package.clone();
                    package.resolve_libraries = libraries.is_active();
                    package.include_binary_siblings = include_binary_siblings
                        .upgrade()
                        .is_some_and(|row| row.is_active());
                    if choose_target {
                        package.use_container = true;
                        package.rpm_family = if rpm_target.selected() == 1 {
                            "opensuse"
                        } else {
                            "fedora"
                        }
                        .into();
                    }
                    let runtime = runtime.clone();
                    if kind == "setup" {
                        let title =
                            format!("{} · {}", tr("Installing program or game"), package.name);
                        run_job_with_progress(
                            &app,
                            &window,
                            &title,
                            Some(&progress),
                            move |logger| {
                                installer_with_output(logger)?
                                    .install_windows(&package, &runtime)
                                    .map(Some)
                            },
                        );
                    } else {
                        let title = format!("{} · {}", tr("Installing program"), package.name);
                        run_job_with_progress(
                            &app,
                            &window,
                            &title,
                            Some(&progress),
                            move |logger| {
                                let manager = installer_with_output(logger)?;
                                if let Some(command) = setup {
                                    manager.setup_container_support(&command)?;
                                }
                                manager.install_package(&package, &runtime).map(Some)
                            },
                        );
                    }
                }
            });
            actions.append(&install);
            toolbar.add_bottom_bar(&actions);
        }
        Err(error) => {
            if matches!(error, PackliftError::HostAccessRequired) && !cfg!(feature = "sandbox-only")
            {
                let enable = text_button(tr("Enable access to your system…"));
                enable.set_halign(gtk::Align::Start);
                let parent = window.downgrade();
                enable.connect_clicked(move |_| {
                    if let Some(window) = parent.upgrade() {
                        show_host_access_dialog(&window);
                    }
                });
                body.append(&enable);
            }
            let title = gtk::Label::new(Some(tr("Could not open package")));
            title.add_css_class("title-2");
            title.set_xalign(0.0);
            body.append(&title);
            let message = if matches!(&error, PackliftError::Message(message) if message == packlift::installer::ARCHIVED_FLATPAK)
            {
                tr(packlift::installer::ARCHIVED_FLATPAK).into()
            } else if matches!(error, PackliftError::HostAccessRequired) {
                tr("This format needs system access. In sandbox mode, choose a type 2 AppImage or a Linux TAR archive.").into()
            } else {
                error.to_string()
            };
            body.append(&notice_row("dialog-error-symbolic", &message, "error"));
            let file = gtk::Label::new(Some(&path.display().to_string()));
            file.set_wrap(true);
            file.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            file.set_xalign(0.0);
            file.add_css_class("dim-label");
            body.append(&file);
        }
    }
}

fn package_identity(package: &Package, path: &Path) -> gtk::Box {
    let hero = gtk::Box::new(gtk::Orientation::Vertical, 6);
    hero.set_margin_bottom(4);
    hero.append(&package_image(package, 72));
    let title = home_label(&package.name, "title-1");
    title.set_xalign(0.5);
    title.set_justify(gtk::Justification::Center);
    hero.append(&title);
    let identity = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    identity.set_halign(gtk::Align::Center);
    // ZIP and TAR share the archive installer but have distinct display names.
    let format = if package.kind == "tar"
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        "ZIP".to_owned()
    } else {
        match package.kind.as_str() {
            "flatpak" | "flatpakref" => "Flatpak".into(),
            "appimage" => "AppImage".into(),
            _ => package.kind.to_uppercase(),
        }
    };
    let badge = home_label(&format, "packlift-package-format");
    badge.set_valign(gtk::Align::Center);
    identity.append(&badge);
    let mut metadata = Vec::new();
    if !package.version.is_empty() {
        metadata.push(tr("Version {version}").replace("{version}", &package.version));
    }
    if !package.architecture.is_empty() {
        metadata.push(package.architecture.clone());
    }
    if let Ok(file) = std::fs::metadata(path) {
        metadata.push(human_size(file.len()));
    }
    if !metadata.is_empty() {
        identity.append(&home_label(
            &metadata.join(" · "),
            "packlift-package-detail",
        ));
    }
    hero.append(&identity);
    hero
}

fn package_note(icon_name: &str, title: &str, detail: &str, style: &str) -> gtk::Box {
    let note = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    note.add_css_class("packlift-package-note");
    match style {
        "warning" => note.add_css_class("packlift-package-warning"),
        "success" => note.add_css_class("packlift-package-success"),
        _ => {}
    }
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(18);
    icon.set_valign(gtk::Align::Start);
    icon.add_css_class(style);
    note.append(&icon);
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 3);
    labels.set_hexpand(true);
    labels.append(&home_label(title, "heading"));
    let detail = home_label(detail, "packlift-package-detail");
    detail.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    labels.append(&detail);
    note.append(&labels);
    note
}

fn package_image(package: &Package, size: i32) -> gtk::Image {
    let texture = package
        .icon
        .as_ref()
        .filter(|path| path.is_file())
        .and_then(|path| gtk::gdk::Texture::from_file(&gio::File::for_path(path)).ok());
    let flatpak = matches!(package.kind.as_str(), "flatpak" | "flatpakref");
    let texture = texture.or_else(|| {
        (flatpak && package.identifier == APP_ID)
            .then(|| {
                let bytes = glib::Bytes::from_static(include_bytes!(
                    "../data/io.github.luis_gustavo_git_hub.Packlift.png"
                ));
                gtk::gdk::Texture::from_bytes(&bytes).ok()
            })
            .flatten()
    });
    let image = if let Some(texture) = texture {
        gtk::Image::from_paintable(Some(&texture))
    } else {
        let has_icon = flatpak
            && gtk::gdk::Display::default().is_some_and(|display| {
                gtk::IconTheme::for_display(&display).has_icon(&package.identifier)
            });
        if has_icon {
            gtk::Image::from_icon_name(&package.identifier)
        } else {
            let identity = if package.identifier.is_empty() {
                package.name.as_str()
            } else {
                package.identifier.as_str()
            };
            let bytes = glib::Bytes::from_static(packlift::fallback_icons::icon_svg(identity));
            gtk::gdk::Texture::from_bytes(&bytes)
                .ok()
                .map(|texture| gtk::Image::from_paintable(Some(&texture)))
                .unwrap_or_default()
        }
    };
    image.set_pixel_size(size);
    image
}

fn notice_row(icon_name: &str, text: &str, style: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("card");
    row.set_margin_top(2);
    row.set_margin_bottom(2);
    row.set_margin_start(2);
    row.set_margin_end(2);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(18);
    icon.add_css_class(style);
    icon.set_valign(gtk::Align::Start);
    row.append(&icon);
    let message = gtk::Label::new(Some(text));
    message.set_wrap(true);
    message.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    message.set_xalign(0.0);
    message.set_hexpand(true);
    message.add_css_class(style);
    row.append(&message);
    row
}

fn choose_windows_action(
    app: &adw::Application,
    parent: &adw::ApplicationWindow,
    package: &Package,
    runtime: &str,
) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(
        tr("Choose how to use this .exe"),
        "",
    )));
    let previous = back_to_previous(&toolbar, &header, parent);
    toolbar.add_top_bar(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
    body.set_margin_top(24);
    body.set_margin_bottom(22);
    body.set_margin_start(24);
    body.set_margin_end(24);
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let image = package_image(package, 56);
    let icon_frame = gtk::Frame::new(None);
    icon_frame.add_css_class("card");
    icon_frame.set_child(Some(&image));
    hero.append(&icon_frame);
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let title = gtk::Label::new(Some(tr("What is this .exe file?")));
    title.add_css_class("title-2");
    title.set_xalign(0.0);
    heading.append(&title);
    let subtitle = gtk::Label::new(Some(tr(
        "Choose the option that matches the file you selected.",
    )));
    subtitle.add_css_class("dim-label");
    subtitle.set_wrap(true);
    subtitle.set_xalign(0.0);
    heading.append(&subtitle);
    hero.append(&heading);
    body.append(&hero);

    let package_to_add = package.clone();
    let runtime_to_add = runtime.to_owned();
    let app_to_add = app.clone();
    let parent_to_add = parent.clone();

    let add = choice_button(
        tr("Add an installed program or game"),
        tr("Creates a menu shortcut for this .exe. Use this if the game or app is already installed."),
        false,
    );
    add.connect_clicked(move |_| {
        let package = package_to_add.clone();
        let runtime = runtime_to_add.clone();
        run_job(
            &app_to_add,
            &parent_to_add,
            tr("Adding program or game to menu"),
            move |logger| {
                installer_with_output(logger)?
                    .add_game(&package, &runtime)
                    .map(Some)
            },
        );
    });
    body.append(&add);

    let package_to_install = package.clone();
    let runtime_to_install = runtime.to_owned();
    let app_to_install = app.clone();
    let parent_to_install = parent.clone();

    let install = choice_button(
        tr("Run this as an installer"),
        tr("Use this if the .exe contains setup and needs to install the program first."),
        true,
    );
    install.connect_clicked(move |_| {
        let package = package_to_install.clone();
        let runtime = runtime_to_install.clone();
        run_job(
            &app_to_install,
            &parent_to_install,
            tr("Installing program or game"),
            move |logger| {
                installer_with_output(logger)?
                    .install_windows(&package, &runtime)
                    .map(Some)
            },
        );
    });
    body.append(&install);

    let cancel = text_button(tr("Cancel"));
    cancel.set_hexpand(true);
    let window = parent.downgrade();
    cancel.connect_clicked(move |_| {
        if let (Some(window), Some(previous)) = (window.upgrade(), previous.as_ref()) {
            previous.restore(&window);
        }
    });
    body.append(&cancel);
    toolbar.set_content(Some(&body));
    operations_ui::attach_button(&header);
    parent.set_content(Some(&toolbar));
    add.grab_focus();
}

fn choice_button(title: &str, description: &str, suggested: bool) -> gtk::Button {
    let button = gtk::Button::new();
    if suggested {
        button.add_css_class("suggested-action");
    } else {
        button.add_css_class("card");
    }
    button.set_hexpand(true);
    button.set_size_request(-1, 82);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_margin_top(10);
    content.set_margin_bottom(10);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let title_label = gtk::Label::new(Some(title));
    title_label.add_css_class("heading");
    title_label.set_xalign(0.0);
    let description_label = gtk::Label::new(Some(description));
    description_label.add_css_class("dim-label");
    description_label.set_wrap(true);
    description_label.set_xalign(0.0);
    content.append(&title_label);
    content.append(&description_label);
    button.set_child(Some(&content));
    button
}

fn run_job<F>(app: &adw::Application, window: &adw::ApplicationWindow, title: &str, task: F)
where
    F: FnOnce(LogHandler) -> Result<Option<Value>> + Send + 'static,
{
    run_job_with_progress(app, window, title, None, task);
}

fn run_job_with_progress<F>(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    title: &str,
    inline: Option<&gtk::Box>,
    task: F,
) where
    F: FnOnce(LogHandler) -> Result<Option<Value>> + Send + 'static,
{
    let library = window.widget_name() == "packlift-library";
    let package_review = window.widget_name() == "packlift-package-review";
    if operations_ui::has_active_title(title)
        || inline.map_or_else(
            || !library && window.has_css_class("packlift-running-job"),
            gtk::prelude::WidgetExt::is_visible,
        )
    {
        return;
    }
    let is_inline = inline.is_some();
    if let Some(slot) = inline {
        if !package_review {
            slot.append(&home_label(tr("In the operations queue"), "caption"));
        }
        slot.set_visible(true);
    } else if !library {
        window.add_css_class("packlift-running-job");
    }

    let progress_slot = inline.map(ObjectExt::downgrade);
    let release_slot = progress_slot.clone();
    let owner = window.downgrade();
    let current_page = |window: &adw::ApplicationWindow| {
        let content = window.content()?;
        if let Some(stack) = content.downcast_ref::<gtk::Stack>() {
            return stack.visible_child();
        }
        Some(content)
    };
    let original = current_page(window).map(|content| content.downgrade());
    let application = app.clone();
    let completed_owner = owner.clone();
    let id = operations_ui::submit(
        app.upcast_ref(),
        title,
        task,
        move |result| {
            let window = completed_owner
                .upgrade()
                .filter(|window| window.application().is_some());
            let still_here = window.as_ref().is_some_and(|window| {
                original.as_ref().and_then(glib::WeakRef::upgrade) == current_page(window)
            });
            if let Ok(Some(record)) = &result {
                if record["method"] == "flatpak"
                    && record["flatpak_already_installed"] != true
                    && !(package_review && still_here)
                {
                    notify_flatpak_installed(&application, record);
                }
            }
            let Some(window) = window else {
                return;
            };
            match result {
                Err(PackliftError::InstalledExecutableRequired { package, runtime }) => {
                    choose_installed_executable(&application, &window, *package, runtime);
                }
                Err(PackliftError::ExecutableSelectionFailed {
                    package,
                    runtime,
                    reason,
                }) => {
                    choose_installed_executable(&application, &window, *package, runtime);
                    show_error(&window, &reason);
                }
                Err(error) if (package_review || !is_inline) && still_here => {
                    show_error(&window, &error.to_string())
                }
                Ok(Some(record))
                    if still_here && (package_review || record["method"] != "flatpak") =>
                {
                    show_success(&application, &window, &record);
                }
                Ok(_) => {
                    if window.widget_name() == "packlift-library"
                        || (still_here && window.has_css_class("packlift-package-window"))
                    {
                        render_home(&application, &window);
                    }
                }
                Err(_) => {}
            }
        },
        move || {
            if let Some(window) = owner.upgrade() {
                if !is_inline && !library {
                    window.remove_css_class("packlift-running-job");
                }
            }
            if let Some(slot) = release_slot.and_then(|slot| slot.upgrade()) {
                while let Some(child) = slot.first_child() {
                    slot.remove(&child);
                }
                slot.set_visible(false);
            }
        },
    );
    if let Some(slot) = progress_slot
        .and_then(|slot| slot.upgrade())
        .filter(|_| package_review)
    {
        operations_ui::track(&slot, id, title);
    }
}

fn choose_installed_executable(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    package: Package,
    runtime: String,
) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(
        tr("Choose the installed executable"),
        "",
    )));
    back_to_previous(&toolbar, &header, window);
    toolbar.add_top_bar(&header);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(18);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    body.append(&home_label(tr("Windows installer finished"), "title-2"));
    body.append(&home_label(tr("Packlift could not identify a single program to open. Select the game's .exe from the folder where it was installed."), "dim-label"));
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let drive = packlift::installer::pending_setup_drive(&packlift_data_dir(), &package, &runtime);
    actions.append(&prefix_path_button(window, drive.clone()));
    let choose = text_button(tr("Choose .exe…"));
    choose.add_css_class("suggested-action");
    actions.append(&choose);
    let parent = window.downgrade();
    let app = app.clone();
    choose.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title(tr("Choose the installed executable"))
            .build();
        if drive.is_dir() {
            dialog.set_initial_folder(Some(&gio::File::for_path(&drive)));
        } else if let Some(folder) = package.path.parent() {
            dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
        }
        let app = app.clone();
        let package = package.clone();
        let runtime = runtime.clone();
        let parent = window.downgrade();
        dialog.open(Some(&window), None::<&gio::Cancellable>, move |result| {
            let (Ok(file), Some(window)) = (result, parent.upgrade()) else {
                return;
            };
            let Some(path) = file.path() else { return };
            run_job(
                &app,
                &window,
                tr("Adding program or game to menu"),
                move |logger| match installer_with_output(logger)?
                    .finish_windows_installation(&package, &runtime, &path)
                {
                    Ok(record) => Ok(Some(record)),
                    Err(error) => Err(PackliftError::ExecutableSelectionFailed {
                        package: Box::new(package),
                        runtime,
                        reason: error.to_string(),
                    }),
                },
            );
        });
    });
    body.append(&actions);
    toolbar.set_content(Some(&body));
    operations_ui::attach_button(&header);
    window.set_content(Some(&toolbar));
    choose.grab_focus();
}

fn notify_flatpak_installed(app: &adw::Application, record: &Value) {
    let notification = gio::Notification::new(tr("Installation complete"));
    let name = record["name"].as_str().unwrap_or(tr("Program"));
    notification.set_body(Some(&tr("{name} was installed.").replace("{name}", name)));
    if let (Some(target), Some(scope)) =
        (record["target"].as_str(), record["flatpak_scope"].as_str())
    {
        let action = "app.open-installed-flatpak";
        let parameter = (scope, target).to_variant();
        notification.add_button_with_target_value(tr("Open"), action, Some(&parameter));
        notification.set_default_action_and_target_value(action, Some(&parameter));
    }
    app.send_notification(None, &notification);
}

fn show_success(app: &adw::Application, window: &adw::ApplicationWindow, record: &Value) {
    let app = app.clone();
    let package_review = window.widget_name() == "packlift-package-review";
    let already_installed = record["flatpak_already_installed"] == true;
    let self_install = record["flatpak_app_id"] == APP_ID;
    let record_is_flatpak = record["method"] == "flatpak";
    let target = window.downgrade();
    let finish = Rc::new(move || {
        if let Some(window) = target.upgrade() {
            if package_review && record_is_flatpak {
                window.close();
            } else {
                render_home(&app, &window);
            }
        }
    });
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(22);
    body.set_margin_bottom(22);
    body.set_margin_start(28);
    body.set_margin_end(28);
    body.set_valign(gtk::Align::Center);

    let icon = record_image(record, 72);
    let icon_frame = gtk::Frame::new(None);
    icon_frame.add_css_class("card");
    icon_frame.set_halign(gtk::Align::Center);
    icon_frame.set_child(Some(&icon));
    body.append(&icon_frame);

    let is_game = record["game_shortcut"].as_bool().unwrap_or(false);
    let title = gtk::Label::new(Some(if is_game {
        tr("Game added to Packlift")
    } else if already_installed {
        tr("Already installed")
    } else {
        tr("Installation complete")
    }));
    title.add_css_class("title-2");
    title.set_halign(gtk::Align::Center);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    body.append(&title);
    let name = record["name"].as_str().unwrap_or(tr("Program"));
    let runnable = record["exports"][0]["argv"].is_array();
    let message = if already_installed {
        tr("This version of {name} is already installed.").replace("{name}", name)
    } else if self_install {
        tr("Close all Packlift windows and open it again from your app menu to use this version.")
            .to_owned()
    } else if runnable {
        tr("{name} is ready to use.").replace("{name}", name)
    } else {
        tr("{name} is installed. This package has no application launcher.").replace("{name}", name)
    };
    let description = gtk::Label::new(Some(&message));
    description.set_wrap(true);
    description.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    description.set_halign(gtk::Align::Center);
    description.add_css_class("dim-label");
    body.append(&description);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::Center);
    actions.set_margin_top(4);
    let close = text_button(tr("Close"));
    let close_page = finish.clone();
    close.connect_clicked(move |_| close_page());
    actions.append(&close);
    if record["method"].as_str() == Some("wine") {
        let data = packlift_data_dir();
        let runtime = record["runtime"].as_str().unwrap_or_default();
        if let Some(prefix) = packlift::installer::registered_windows_prefix(&data, record) {
            actions.append(&prefix_path_button_with_label(
                window,
                prefix,
                if is_game {
                    tr("Open game prefix")
                } else {
                    tr("Open prefix folder")
                },
            ));
        } else {
            actions.append(&prefix_folder_button(window, runtime));
        }
    }
    let open = gtk::Button::with_label(tr("Open"));
    open.add_css_class("suggested-action");
    let record = record.clone();
    let weak_window = window.downgrade();
    open.connect_clicked(move |_| {
        if let Err(error) = installer().and_then(|manager| manager.launch(&record)) {
            if let Some(window) = weak_window.upgrade() {
                show_error(&window, &error.to_string());
            }
        } else {
            finish();
        }
    });
    if runnable && !self_install {
        actions.append(&open);
    }
    body.append(&actions);
    window.set_content(Some(&body));
    close.grab_focus();
}

fn prefix_folder_button(window: &adw::ApplicationWindow, runtime: &str) -> gtk::Button {
    prefix_path_button(window, windows_prefix_drive(&packlift_data_dir(), runtime))
}

fn prefix_path_button(window: &adw::ApplicationWindow, path: std::path::PathBuf) -> gtk::Button {
    prefix_path_button_with_label(window, path, tr("Open prefix folder"))
}

fn prefix_path_button_with_label(
    window: &adw::ApplicationWindow,
    path: std::path::PathBuf,
    label: &str,
) -> gtk::Button {
    let button = text_button(label);
    let parent = window.downgrade();
    button.connect_clicked(move |_| {
        if let Some(window) = parent.upgrade() {
            show_prefix_path(&window, &path);
        }
    });
    button
}

fn show_prefix_path(window: &adw::ApplicationWindow, path: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let parent = window.downgrade();
    launcher.open_containing_folder(Some(window), None::<&gio::Cancellable>, move |result| {
        if let (Err(error), Some(window)) = (result, parent.upgrade()) {
            let message = tr("Could not open the prefix folder: {error}")
                .replace("{error}", &error.to_string());
            show_error(&window, &message);
        }
    });
}

fn record_image(record: &Value, size: i32) -> gtk::Image {
    let icon = record["exports"][0]["icon"].as_str().unwrap_or("");
    if record["method"] == "flatpak" {
        if let Some(paintable) = flatpak_icon(record, size) {
            let image = gtk::Image::from_paintable(Some(&paintable));
            image.set_pixel_size(size);
            return image;
        }
    }
    let texture = Path::new(icon)
        .is_file()
        .then(|| gtk::gdk::Texture::from_file(&gio::File::for_path(icon)).ok())
        .flatten();
    let named_icon_exists = !icon.is_empty()
        && !Path::new(icon).is_absolute()
        && gtk::gdk::Display::default()
            .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(icon));
    let image = if let Some(texture) = texture {
        gtk::Image::from_paintable(Some(&texture))
    } else if named_icon_exists {
        gtk::Image::from_icon_name(icon)
    } else {
        let identity = record["flatpak_app_id"]
            .as_str()
            .or_else(|| record["id"].as_str())
            .unwrap_or(icon);
        fallback_icon_image(identity, size)
    };
    image.set_pixel_size(size);
    image
}

fn refresh_library_icon(image: &gtk::Image, record: &Value) {
    let replacement = record_image(record, image.pixel_size());
    image.set_paintable(replacement.paintable().as_ref());
}

fn fallback_icon_image(identity: &str, size: i32) -> gtk::Image {
    let bytes = glib::Bytes::from_static(packlift::fallback_icons::icon_svg(identity));
    let image = gtk::gdk::Texture::from_bytes(&bytes)
        .ok()
        .map(|texture| gtk::Image::from_paintable(Some(&texture)))
        .unwrap_or_default();
    image.set_pixel_size(size);
    image
}

fn flatpak_icon(record: &Value, size: i32) -> Option<gtk::gdk::Paintable> {
    let id = record["flatpak_app_id"]
        .as_str()
        .or_else(|| record["exports"][0]["icon"].as_str())?;
    if !valid_flatpak_icon_component(id) {
        return None;
    }
    // Inside a Flatpak sandbox XDG_DATA_HOME points into this app's private
    // data directory. Use Packlift's host-aware data home to find the icons
    // exported by applications installed for the user.
    let user_flatpak = std::env::var_os("FLATPAK_USER_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| packlift::system::data_home().join("flatpak"));
    let system_flatpak = std::env::var_os("FLATPAK_SYSTEM_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/var/lib/flatpak".into());
    let installations = if record["flatpak_scope"] == "user" {
        [user_flatpak, system_flatpak]
    } else {
        [system_flatpak, user_flatpak]
    };
    let installed_icon = installations
        .iter()
        .find_map(|installation| installed_flatpak_icon(record, id, installation, size));
    installed_icon.or_else(|| {
        let data_dirs = std::env::var_os("XDG_DATA_DIRS")?;
        std::env::split_paths(&data_dirs)
            .find_map(|path| installed_flatpak_icon(record, id, &path.join("flatpak"), size))
    })
}

fn flatpak_app_icon(reference: &str, size: i32) -> Option<gtk::gdk::Paintable> {
    let (id, arch, branch) = flatpak_reference_parts(reference)?;
    let target = match (arch, branch) {
        (Some(arch), Some(branch)) => format!("app/{id}/{arch}/{branch}"),
        _ => String::new(),
    };
    flatpak_icon(
        &serde_json::json!({
            "flatpak_app_id": id,
            "flatpak_scope": "user",
            "target": target,
        }),
        size,
    )
}

fn flatpak_app_name(reference: &str) -> String {
    let Some((id, _, _)) = flatpak_reference_parts(reference) else {
        return reference.to_owned();
    };
    let user_flatpak = std::env::var_os("FLATPAK_USER_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| packlift::system::data_home().join("flatpak"));
    let system_flatpak = std::env::var_os("FLATPAK_SYSTEM_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/var/lib/flatpak".into());
    for installation in [&user_flatpak, &system_flatpak] {
        if let Some(name) = flatpak_app_name_from_installation(reference, installation) {
            return name;
        }
    }
    humanize_flatpak_id(id)
}

fn flatpak_reference_parts(reference: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
    let reference = reference
        .strip_prefix("app/")
        .or_else(|| reference.strip_prefix("runtime/"))
        .unwrap_or(reference);
    let mut parts = reference.split('/');
    let id = parts.next()?;
    if !valid_flatpak_icon_component(id) {
        return None;
    }
    let arch = parts.next();
    let branch = parts.next();
    if parts.next().is_some()
        || arch.is_some_and(|part| !valid_flatpak_icon_component(part))
        || branch.is_some_and(|part| !valid_flatpak_icon_component(part))
        || arch.is_some() != branch.is_some()
    {
        return None;
    }
    Some((id, arch, branch))
}

fn flatpak_app_name_from_installation(reference: &str, installation: &Path) -> Option<String> {
    let (id, arch, branch) = flatpak_reference_parts(reference)?;
    let app = installation.join("app").join(id);
    let deployment = match (arch, branch) {
        (Some(arch), Some(branch)) => app.join(arch).join(branch).join("active"),
        _ => app.join("current/active"),
    };
    let mut desktop_roots = Vec::new();
    if deployment.is_dir() {
        desktop_roots.push(deployment.join("export/share/applications"));
        desktop_roots.push(deployment.join("files/share/applications"));
    }
    desktop_roots.push(installation.join("exports/share/applications"));
    let mut desktop_ids = deployment_desktop_ids(&deployment, id);
    desktop_ids.push(format!("{id}.desktop"));
    for desktop_id in desktop_ids {
        if !desktop_id.ends_with(".desktop") || desktop_id.contains(['/', '\\']) {
            continue;
        }
        for root in &desktop_roots {
            if let Some(name) = desktop_display_name(&root.join(&desktop_id)) {
                return Some(name);
            }
        }
    }
    None
}

fn desktop_display_name(path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    let mut in_desktop_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
        } else if in_desktop_entry {
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim();
                if key.trim() == "Name" && !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn humanize_flatpak_id(id: &str) -> String {
    let short = id.rsplit('.').next().unwrap_or(id).replace(['-', '_'], " ");
    let mut name = String::new();
    let mut previous_lowercase = false;
    for character in short.chars() {
        if character.is_ascii_uppercase() && previous_lowercase {
            name.push(' ');
        }
        previous_lowercase = character.is_ascii_lowercase() || character.is_ascii_digit();
        name.push(character);
    }
    name
}

fn installed_flatpak_icon(
    record: &Value,
    id: &str,
    installation: &Path,
    size: i32,
) -> Option<gtk::gdk::Paintable> {
    let app = installation.join("app").join(id);
    let exact_deployment = record["target"].as_str().and_then(|target| {
        let target = target.strip_prefix("app/").unwrap_or(target);
        let (target_id, rest) = target.split_once('/')?;
        let (arch, branch) = rest.split_once('/')?;
        (id == target_id
            && valid_flatpak_icon_component(arch)
            && valid_flatpak_icon_component(branch))
        .then(|| app.join(arch).join(branch).join("active"))
        .filter(|path| path.is_dir())
    });
    let deployment = exact_deployment.unwrap_or_else(|| app.join("current/active"));
    let mut icon_roots = Vec::new();
    let mut desktop_roots = Vec::new();
    if deployment.is_dir() {
        icon_roots.push(deployment.join("export/share/icons"));
        icon_roots.push(deployment.join("files/share/icons"));
        desktop_roots.push(deployment.join("export/share/applications"));
        desktop_roots.push(deployment.join("files/share/applications"));
    }
    let exports = installation.join("exports/share");
    icon_roots.push(exports.join("icons"));
    desktop_roots.push(exports.join("applications"));
    let mut desktop_names = deployment_desktop_ids(&deployment, id);
    desktop_names.push(format!("{id}.desktop"));
    let mut icon_names = Vec::new();
    for desktop in desktop_names {
        for directory in &desktop_roots {
            if let Some(name) = desktop_icon_name(&directory.join(&desktop)) {
                if !icon_names.contains(&name) {
                    icon_names.push(name);
                }
            }
        }
    }
    icon_names.push(id.to_owned());
    icon_roots.retain(|path| path.is_dir());
    if icon_roots.is_empty() {
        return None;
    }

    // Like Flatseal, use the deployed icon theme. Keep each lookup scoped
    // to this installation so different branches cannot override one another.
    let theme = gtk::IconTheme::new();
    let search_paths: Vec<_> = icon_roots.iter().map(|path| path.as_path()).collect();
    theme.set_search_path(&search_paths);
    theme.set_theme_name(Some("hicolor"));
    let hicolor_roots: Vec<_> = icon_roots.iter().map(|path| path.join("hicolor")).collect();
    icon_names.iter().find_map(|name| {
        if theme.has_icon(name) {
            let icon = theme.lookup_icon(
                name,
                &[],
                size,
                1,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            );
            return Some(icon.upcast());
        }
        // Some packages specify an extension in Icon=, which GTK's named
        // lookup does not handle.
        let path = find_flatpak_icon(name, &hicolor_roots)?;
        gtk::gdk::Texture::from_file(&gio::File::for_path(path))
            .ok()
            .map(|texture| texture.upcast())
    })
}

fn valid_flatpak_icon_component(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn deployment_desktop_ids(deployment: &Path, id: &str) -> Vec<String> {
    for path in [
        deployment.join(format!("files/share/metainfo/{id}.metainfo.xml")),
        deployment.join(format!("files/share/appdata/{id}.appdata.xml")),
    ] {
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(xml) = roxmltree::Document::parse(&contents) else {
            continue;
        };
        return xml
            .descendants()
            .filter(|node| {
                node.has_tag_name("launchable") && node.attribute("type") == Some("desktop-id")
            })
            .filter_map(|node| node.text().map(str::trim))
            .filter(|name| name.ends_with(".desktop") && !name.contains(['/', '\\']))
            .map(str::to_owned)
            .collect();
    }
    Vec::new()
}

fn desktop_icon_name(path: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    let mut in_desktop_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
        } else if in_desktop_entry {
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim();
                if key.trim() == "Icon"
                    && !value.is_empty()
                    && !value.contains('/')
                    && !value.contains('\\')
                {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn find_flatpak_icon(id: &str, roots: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    const SIZES: [&str; 11] = [
        "scalable",
        "1024x1024",
        "512x512",
        "256x256",
        "128x128",
        "96x96",
        "64x64",
        "48x48",
        "32x32",
        "24x24",
        "16x16",
    ];
    let icon_name = Path::new(id).file_name()?.to_str()?;
    let extension = Path::new(icon_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            ["svg", "png", "xpm"]
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
        .map(|extension| {
            (
                icon_name.trim_end_matches(&format!(".{extension}")),
                extension,
            )
        });
    let (stem, extension) = extension.unwrap_or((icon_name, ""));
    for root in roots {
        for size in SIZES {
            for extension in [extension, "svg", "png", "xpm"] {
                if extension.is_empty() {
                    continue;
                }
                let path = root
                    .join(size)
                    .join("apps")
                    .join(format!("{stem}.{extension}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(test)]
#[test]
fn flatpak_icons_are_resolved_from_exported_theme_paths() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("packlift-flatpak-icon-{}", std::process::id()));
    let icon = root.join("64x64/apps/org.example.Editor.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    fs::write(&icon, b"icon").unwrap();
    assert_eq!(
        find_flatpak_icon("org.example.Editor", std::slice::from_ref(&root)),
        Some(icon)
    );
    let explicit_extension = root.join("128x128/apps/editor-logo.svg");
    fs::create_dir_all(explicit_extension.parent().unwrap()).unwrap();
    fs::write(&explicit_extension, b"icon").unwrap();
    assert_eq!(
        find_flatpak_icon("editor-logo.svg", std::slice::from_ref(&root)),
        Some(explicit_extension)
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn flatpak_operation_name_comes_from_the_installed_desktop_entry() {
    use std::fs;

    let root = std::env::temp_dir().join(format!(
        "packlift-flatpak-operation-name-{}",
        std::process::id()
    ));
    let app_id = "org.example.Editor";
    let desktop = root
        .join("app")
        .join(app_id)
        .join("x86_64/stable/active/files/share/applications")
        .join(format!("{app_id}.desktop"));
    fs::create_dir_all(desktop.parent().unwrap()).unwrap();
    fs::write(
        &desktop,
        "[Desktop Entry]\nComment=Ignore this line\nName=Text Editor\nName[en]=Localized name\n",
    )
    .unwrap();

    assert_eq!(
        flatpak_app_name_from_installation(&format!("{app_id}/x86_64/stable"), &root),
        Some("Text Editor".to_owned())
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn fallback_app_icons_are_renderable_svg_images() {
    for index in 0..packlift::fallback_icons::ICON_COUNT {
        let bytes = glib::Bytes::from_static(packlift::fallback_icons::icon_svg_at(index));
        assert!(
            gtk::gdk::Texture::from_bytes(&bytes).is_ok(),
            "fallback icon {index} could not be decoded"
        );
    }
}

#[cfg(test)]
#[test]
fn flatpak_icon_lookup_uses_icon_name_from_desktop_file() {
    use std::fs;

    let root = std::env::temp_dir().join(format!(
        "packlift-flatpak-desktop-icon-{}",
        std::process::id()
    ));
    let app_id = "org.example.Editor";
    // Flatpak's current deployment is normally reached through symlinks.
    let app = root.join("app").join(app_id);
    let deployment = app.join("x86_64/stable/active");
    let desktop_dir = deployment.join("export/share/applications");
    let metainfo = deployment.join("files/share/metainfo");
    let theme = deployment.join("export/share/icons/hicolor");
    let icon_dir = theme.join("192x192/apps");
    fs::create_dir_all(&desktop_dir).unwrap();
    fs::create_dir_all(&metainfo).unwrap();
    fs::create_dir_all(&icon_dir).unwrap();
    std::os::unix::fs::symlink("x86_64/stable", app.join("current")).unwrap();
    fs::write(
        metainfo.join(format!("{app_id}.metainfo.xml")),
        "<component><launchable type='desktop-id'>org.example.Editor.Main.desktop</launchable></component>",
    )
    .unwrap();
    fs::write(
        desktop_dir.join("org.example.Editor.Main.desktop"),
        "[Desktop Entry]\nName=Editor\nIcon=editor-brand\n",
    )
    .unwrap();
    fs::write(
        theme.join("index.theme"),
        "[Icon Theme]\nName=hicolor\nComment=Test theme\nDirectories=192x192/apps\n\n[192x192/apps]\nSize=192\nContext=Applications\nType=Fixed\n",
    )
    .unwrap();
    let icon = icon_dir.join("editor-brand.png");
    fs::write(
        &icon,
        include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png"),
    )
    .unwrap();
    gtk::test_synced(move || {
        let resolved = installed_flatpak_icon(&serde_json::json!({}), app_id, &root, 92)
            .unwrap()
            .downcast::<gtk::IconPaintable>()
            .unwrap();
        assert_eq!(
            resolved
                .file()
                .unwrap()
                .path()
                .unwrap()
                .canonicalize()
                .unwrap(),
            icon
        );
        fs::remove_dir_all(root).unwrap();
    });
}

#[cfg(test)]
#[test]
fn flatpak_icon_uses_artwork_from_the_installed_branch() {
    use std::fs;

    let root = std::env::temp_dir().join(format!(
        "packlift-flatpak-deployment-icon-{}",
        std::process::id()
    ));
    let id = "org.example.Editor";
    let target = format!("{id}/x86_64/beta");
    let share = root.join("app").join(&target).join("active/files/share");
    let desktop_dir = share.join("applications");
    fs::create_dir_all(&desktop_dir).unwrap();
    fs::write(
        desktop_dir.join(format!("{id}.desktop")),
        "[Desktop Entry]\nName=Editor\nIcon=editor-beta\n",
    )
    .unwrap();
    let icon = share.join("icons/hicolor/256x256/apps/editor-beta.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    fs::write(
        &icon,
        include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png"),
    )
    .unwrap();
    let exported = root.join("exports/share/icons/hicolor/256x256/apps");
    fs::create_dir_all(&exported).unwrap();
    fs::write(exported.join(format!("{id}.png")), b"other branch").unwrap();

    let record = serde_json::json!({"target": target});
    gtk::test_synced(move || {
        let resolved = installed_flatpak_icon(&record, id, &root, 42).unwrap();
        // This deployment has no custom index.theme and still resolves.
        if let Ok(paintable) = resolved.downcast::<gtk::IconPaintable>() {
            assert_eq!(paintable.file().unwrap().path(), Some(icon));
        }
        fs::remove_dir_all(root).unwrap();
    });
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn show_error(window: &adw::ApplicationWindow, message: &str) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Packlift", "")));
    back_to_previous(&toolbar, &header, window);
    toolbar.add_top_bar(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
    body.set_valign(gtk::Align::Start);
    body.set_margin_top(24);
    body.set_margin_start(20);
    body.set_margin_end(20);
    body.set_margin_bottom(20);
    let title = tr("Packlift could not complete the operation");
    body.append(&home_label(title, "title-2"));
    let detail = home_label(message, "dim-label");
    detail.set_selectable(true);
    body.append(&detail);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let copy = text_button(tr("Copy log"));
    let directory = text_button(tr("Open log folder"));
    directory.connect_clicked(|_| {
        let folder = gio::File::for_path(packlift_data_dir());
        let _ = gio::AppInfo::launch_default_for_uri(&folder.uri(), None::<&gio::AppLaunchContext>);
    });
    copy.connect_clicked(|button| {
        let path = packlift_data_dir().join("flatapk.log");
        let contents = std::fs::read_to_string(path).unwrap_or_else(|error| {
            tr("Could not read the Packlift log: {error}").replace("{error}", &error.to_string())
        });
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(&contents);
            button.set_label(tr("Log copied to clipboard."));
        }
    });
    actions.append(&copy);
    actions.append(&directory);
    body.append(&actions);
    let clamp = adw::Clamp::builder().maximum_size(640).child(&body).build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(&clamp)
        .build();
    toolbar.set_content(Some(&scroll));
    window.set_widget_name("packlift-error");
    window.set_content(Some(&toolbar));
    detail.announce(title, gtk::AccessibleAnnouncementPriority::Medium);
    copy.grab_focus();
}

fn append_appimage_folder_setting(
    window: &adw::ApplicationWindow,
    content: &gtk::Box,
    initial: &str,
) -> adw::EntryRow {
    let appimage_folder = adw::EntryRow::builder()
        .title(tr("Folder for new AppImages (optional)"))
        .build();
    appimage_folder.set_text(initial);
    appimage_folder.set_tooltip_text(Some(tr(
        "Packlift stores each new AppImage in its own folder under this location. Existing apps stay where they are.",
    )));
    let browse = gtk::Button::from_icon_name("folder-open-symbolic");
    browse.add_css_class("flat");
    browse.set_valign(gtk::Align::Center);
    browse.set_tooltip_text(Some(tr("Choose an AppImage folder…")));
    browse.update_property(&[gtk::accessible::Property::Label(tr(
        "Choose an AppImage folder…",
    ))]);
    appimage_folder.add_suffix(&browse);
    let owner = window.downgrade();
    let target = appimage_folder.downgrade();
    browse.connect_clicked(move |_| {
        if let Some(window) = owner.upgrade() {
            let target = target.clone();
            gtk::FileDialog::builder()
                .title(tr("Choose an AppImage folder…"))
                .build()
                .select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                    if let (Some(row), Ok(folder)) = (target.upgrade(), result) {
                        if let Some(path) = folder.path() {
                            row.set_text(&path.to_string_lossy());
                        }
                    }
                });
        }
    });
    content.append(&appimage_folder);
    let folder_note = gtk::Label::new(Some(tr(
        "Leave blank to use Packlift's default location. This applies to future AppImage installs.",
    )));
    folder_note.set_wrap(true);
    folder_note.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    folder_note.set_xalign(0.0);
    folder_note.add_css_class("dim-label");
    content.append(&folder_note);
    appimage_folder
}

fn settings_dialog(window: &adw::ApplicationWindow) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.append(&home_label(
        concat!("Packlift ", env!("CARGO_PKG_VERSION")),
        "title-3",
    ));
    let choices = gtk::DropDown::from_strings(&["Wine", tr("GE-Proton (automatic)")]);
    choices.update_property(&[gtk::accessible::Property::Label(tr(
        "Default Windows runtime",
    ))]);
    if installer()
        .map(|m| m.preferences().0 == "proton")
        .unwrap_or(false)
    {
        choices.set_selected(1);
    }
    content.append(&gtk::Label::new(Some(tr("Default Windows runtime"))));
    content.append(&choices);

    let appimage_folder = append_appimage_folder_setting(
        window,
        &content,
        &installer().map(|m| m.preferences().1).unwrap_or_default(),
    );
    content.append(&windows_ui::default_windows_options_settings(window));

    let associations = text_button(tr("Set as default for supported files"));
    associations.set_sensitive(host_access_available());
    let association_status = gtk::Label::new(Some(
        tr("Applies to your account for DEB, RPM, Arch packages, AppImage, EXE, MSI, SETUP and supported TAR archives."),
    ));
    association_status.set_wrap(true);
    association_status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    association_status.set_xalign(0.0);
    association_status.add_css_class("dim-label");
    let status = association_status.clone();
    associations.connect_clicked(move |button| {
        button.set_sensitive(false);
        status.set_text(tr("Updating file associations…"));
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(installer().and_then(|manager| manager.set_default_file_handler()));
        });
        let button = button.downgrade();
        let status = status.downgrade();
        glib::timeout_add_local(Duration::from_millis(120), move || {
            let (Some(button), Some(status)) = (button.upgrade(), status.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let message = match receiver.try_recv() {
                Ok(Ok(())) => tr("Packlift is now the default for supported files.").into(),
                Ok(Err(error)) => error.to_string(),
                Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    tr("Could not update file associations.").into()
                }
            };
            status.set_text(&message);
            status.announce(&message, gtk::AccessibleAnnouncementPriority::Medium);
            button.set_sensitive(true);
            glib::ControlFlow::Break
        });
    });
    content.append(&associations);
    content.append(&association_status);
    let logs = text_button(tr("View Packlift logs"));
    let weak_window_for_logs = window.downgrade();
    logs.connect_clicked(move |_| {
        if let Some(parent) = weak_window_for_logs.upgrade() {
            show_app_logs(&parent);
        }
    });
    content.append(&logs);
    let save = text_button(tr("Save"));
    save.add_css_class("suggested-action");
    let weak_window = window.downgrade();
    save.connect_clicked(move |_| {
        let runtime = if choices.selected() == 1 {
            "proton"
        } else {
            "wine"
        };
        let appimage_folder = appimage_folder.text().to_string();
        if let Some(window) = weak_window.upgrade() {
            if let Some(app) = window.application().and_downcast::<adw::Application>() {
                run_job(&app, &window, tr("Saving settings"), move |logger| {
                    installer_with_output(logger)?.save_preferences(runtime, &appimage_folder)?;
                    Ok(None)
                });
            }
        }
    });
    show_editor(window, tr("Packlift settings"), &content, &save);
}

fn show_editor(
    window: &adw::ApplicationWindow,
    title: &str,
    body: &gtk::Box,
    action: &gtk::Button,
) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    back_to_previous(&toolbar, &header, window);
    toolbar.add_top_bar(&header);
    action.set_halign(gtk::Align::End);
    body.append(action);
    body.set_valign(gtk::Align::Start);
    let clamp = adw::Clamp::builder().maximum_size(620).child(body).build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(&clamp)
        .build();
    toolbar.set_content(Some(&scroll));
    window.set_content(Some(&toolbar));
    body.child_focus(gtk::DirectionType::TabForward);
}

fn show_app_logs(parent: &adw::ApplicationWindow) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(tr("Packlift logs"), "")));
    back_to_previous(&toolbar, &header, parent);
    toolbar.add_top_bar(&header);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_top(12);
    body.set_margin_bottom(12);
    body.set_margin_start(12);
    body.set_margin_end(12);
    let log_path = packlift_data_dir().join("flatapk.log");
    let log = std::rc::Rc::new(gtk::TextView::new());
    log.set_editable(false);
    log.set_cursor_visible(false);
    log.set_monospace(true);
    log.set_wrap_mode(gtk::WrapMode::WordChar);
    log.buffer()
        .set_text(&std::fs::read_to_string(&log_path).unwrap_or_else(|error| {
            tr("No Packlift log is available yet. {error}").replace("{error}", &error.to_string())
        }));
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(&*log)
        .build();
    body.append(&scroll);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let copy = text_button(tr("Copy all logs"));
    let log_path_copy = log_path.clone();
    copy.connect_clicked(move |button| {
        if let Ok(contents) = std::fs::read_to_string(&log_path_copy) {
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&contents);
                button.set_label(tr("Logs copied"));
            }
        }
    });
    actions.append(&copy);
    body.append(&actions);
    toolbar.set_content(Some(&body));
    parent.set_content(Some(&toolbar));
    copy.grab_focus();
}

#[cfg(test)]
fn with_gtk_test(test: impl FnOnce() + Send + std::panic::UnwindSafe + 'static) {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("GTK tests need a display. Run them with xvfb-run.");
        return;
    }
    gtk::test_synced(test);
}

#[cfg(test)]
#[test]
fn windows_app_details_omit_the_empty_permissions_section() {
    let widgets = library_permissions_widgets("wine", || {
        panic!("Windows app details must not build a Flatpak permissions editor")
    });
    assert!(widgets.is_empty());
}

#[cfg(test)]
#[test]
fn appimages_have_a_dedicated_library_filter_and_label() {
    let appimage = serde_json::json!({
        "id": "current-appimage",
        "method": "local",
        "managed_appimage": true,
        "name": "Current AppImage",
    });
    let appimage_filter = LIBRARY_FILTERS
        .iter()
        .find(|(label, _)| *label == "AppImages")
        .unwrap()
        .1;
    let local_linux_filter = LIBRARY_FILTERS
        .iter()
        .find(|(label, _)| *label == "Local Linux apps")
        .unwrap()
        .1;
    assert!(appimage_filter(&appimage));
    assert!(!local_linux_filter(&appimage));
    assert_eq!(library_subtitle(&appimage), tr("AppImage"));

    let directory = std::env::temp_dir().join(format!(
        "packlift-legacy-appimage-library-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("program.AppImage"), b"legacy image").unwrap();
    let legacy_appimage = serde_json::json!({
        "id": "legacy-appimage",
        "method": "local",
        "name": "Legacy AppImage",
        "directory": directory,
    });
    assert!(appimage_filter(&legacy_appimage));
    assert!(!local_linux_filter(&legacy_appimage));
    std::fs::remove_dir_all(directory).unwrap();

    let local_binary = serde_json::json!({"method":"local", "name":"Local binary"});
    assert!(!appimage_filter(&local_binary));
    assert!(local_linux_filter(&local_binary));
}

#[cfg(test)]
#[test]
fn repaired_library_icon_replaces_the_cached_sidebar_and_detail_image() {
    with_gtk_test(|| {
        let image = gtk::Image::new();
        image.set_pixel_size(48);
        let previous = packlift::fallback_icons::icon_svg("totk");
        let previous = glib::Bytes::from_static(previous);
        image.set_paintable(gtk::gdk::Texture::from_bytes(&previous).ok().as_ref());
        let old_paintable = image.paintable().unwrap();

        let icon_path = std::env::temp_dir().join(format!(
            "packlift-library-icon-refresh-{}.png",
            std::process::id()
        ));
        std::fs::write(
            &icon_path,
            include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png"),
        )
        .unwrap();
        let record = serde_json::json!({
            "id": "totk",
            "method": "local",
            "exports": [{"icon": icon_path}],
        });

        refresh_library_icon(&image, &record);
        let new_paintable = image.paintable().unwrap();
        assert_ne!(old_paintable, new_paintable);
        assert_eq!(new_paintable.intrinsic_width(), 256);
        std::fs::remove_file(icon_path).unwrap();
    });
}

#[cfg(test)]
mod package_review_tests {
    use super::*;

    struct ReviewFixture {
        app: adw::Application,
        window: adw::ApplicationWindow,
        toolbar: adw::ToolbarView,
        scroll: gtk::ScrolledWindow,
        body: gtk::Box,
    }

    fn fixture() -> ReviewFixture {
        static NEXT_TEST_APP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let app_id = format!(
            "io.github.luis_gustavo_git_hub.Packlift.ReviewTest{}",
            NEXT_TEST_APP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let app = adw::Application::builder().application_id(app_id).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let window = package_review_window(&app);
        window.set_widget_name("packlift-package-review");
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.append(&gtk::Label::new(Some("Analyzing package")));
        let scroll = package_review_scroll(&body);
        toolbar.set_content(Some(&scroll));
        window.set_content(Some(&toolbar));
        ReviewFixture {
            app,
            window,
            toolbar,
            scroll,
            body,
        }
    }

    fn widget_is_descendant_of(widget: &gtk::Widget, ancestor: &gtk::Widget) -> bool {
        let mut parent = widget.parent();
        while let Some(current) = parent {
            if current == *ancestor {
                return true;
            }
            parent = current.parent();
        }
        false
    }

    fn assert_review_body_remains_in_original_scroll(fixture: &ReviewFixture) {
        assert_eq!(
            fixture.toolbar.content(),
            Some(fixture.scroll.clone().upcast::<gtk::Widget>()),
            "review must keep the original scrolled window attached to the toolbar"
        );
        assert!(
            widget_is_descendant_of(
                &fixture.body.clone().upcast::<gtk::Widget>(),
                &fixture.scroll.clone().upcast::<gtk::Widget>()
            ),
            "GTK must keep the review body inside the original scrolled window"
        );
        assert!(fixture.body.first_child().is_some());
    }

    #[test]
    fn review_centers_identity_and_distinguishes_signature_states() {
        with_gtk_test(|| {
            for (kind, format, style, class) in [
                ("flatpak", "Flatpak", "warning", "packlift-package-warning"),
                (
                    "appimage",
                    "AppImage",
                    "success",
                    "packlift-package-success",
                ),
            ] {
                let package = Package {
                    kind: kind.into(),
                    name: "LongApplicationName".repeat(6),
                    architecture: "x86_64".into(),
                    version: "1.2".into(),
                    ..Default::default()
                };
                let hero = package_identity(&package, Path::new("example"));
                assert_eq!(hero.orientation(), gtk::Orientation::Vertical);
                let title = hero
                    .first_child()
                    .unwrap()
                    .next_sibling()
                    .and_downcast::<gtk::Label>()
                    .unwrap();
                assert_eq!(title.xalign(), 0.5);
                assert!(title.wraps());
                let row = hero.last_child().unwrap();
                assert_eq!(
                    row.first_child()
                        .and_downcast::<gtk::Label>()
                        .unwrap()
                        .label(),
                    format
                );
                let details = row
                    .last_child()
                    .and_downcast::<gtk::Label>()
                    .unwrap()
                    .label();
                assert!(details.contains("1.2") && details.contains("x86_64"));
                for width in [360, 608] {
                    assert!(hero.measure(gtk::Orientation::Horizontal, -1).0 <= width);
                    assert!(hero.measure(gtk::Orientation::Vertical, width).0 > 72);
                }
                let note =
                    package_note("dialog-information-symbolic", "Signature", "Details", style);
                assert!(note.has_css_class(class));
            }
        });
    }

    #[test]
    fn package_review_distinguishes_portable_zips_from_tar_archives() {
        with_gtk_test(|| {
            let package = Package {
                kind: "tar".into(),
                name: "Example".into(),
                ..Default::default()
            };
            for (name, expected) in [
                ("Example.zip", "ZIP"),
                ("Example.ZIP", "ZIP"),
                ("Example.tar.gz", "TAR"),
            ] {
                let hero = package_identity(&package, Path::new(name));
                let metadata = hero
                    .last_child()
                    .unwrap()
                    .last_child()
                    .and_downcast::<gtk::Label>()
                    .unwrap();
                assert_eq!(metadata.label(), expected);
            }
        });
    }

    #[test]
    fn package_analysis_success_and_error_remain_visible_in_original_scroll() {
        with_gtk_test(check_package_review);
    }

    fn check_package_review() {
        let fixture = fixture();
        let package = Package {
            kind: "binary".into(),
            name: "Example application".into(),
            signature: "verified".into(),
            ..Package::default()
        };
        let plan = packlift::core::Plan {
            method: "native".into(),
            ..packlift::core::Plan::default()
        };

        clear_package_review_body(&fixture.body);
        populate_package_review(
            &fixture.app,
            &fixture.window,
            Path::new("/tmp/example-program"),
            &fixture.body,
            &fixture.toolbar,
            Ok((package, plan)),
        );

        assert_review_body_remains_in_original_scroll(&fixture);
        assert!(fixture.body.first_child().unwrap().is::<gtk::Box>());

        assert_eq!(fixture.window.default_size(), (640, 480));
        assert!(!fixture.window.is_resizable());
        assert!(fixture.scroll.vexpands());
        assert_eq!(
            fixture.scroll.vscrollbar_policy(),
            gtk::PolicyType::Automatic
        );
        assert!(!fixture.scroll.is_overlay_scrolling());

        // A long package review must scroll in a smaller window while the
        // install controls remain outside the scrolling area.
        let tail = gtk::Label::new(Some("Last package detail"));
        tail.set_height_request(640);
        fixture.body.append(&tail);
        fixture.window.present();
        fixture.toolbar.allocate(440, 320, -1, None);
        let adjustment = fixture.scroll.vadjustment();
        let end = adjustment.upper() - adjustment.page_size();
        assert!(end > 0.0);
        adjustment.set_value(end);
        assert_eq!(adjustment.value(), end);
        assert!(fixture.scroll.vscrollbar().is_child_visible());
        let install = find_install_button(fixture.toolbar.upcast_ref()).unwrap();
        assert!(!install.is_ancestor(&fixture.scroll));
        let bounds = install.compute_bounds(&fixture.toolbar).unwrap();
        assert!(bounds.y() + bounds.height() <= 320.0);

        clear_package_review_body(&fixture.body);

        populate_package_review(
            &fixture.app,
            &fixture.window,
            Path::new("/tmp/invalid-package"),
            &fixture.body,
            &fixture.toolbar,
            Err(PackliftError::Message("invalid package".into())),
        );

        assert_review_body_remains_in_original_scroll(&fixture);
        assert!(fixture.body.first_child().unwrap().is::<gtk::Label>());
        fixture.window.close();
    }

    #[test]
    fn showcase_text_uses_card_foreground_inside_white_banner() {
        with_gtk_test(|| {
            let display = gtk::gdk::Display::default().unwrap();
            for (foreground, expected) in [("black", 0.0), ("white", 1.0)] {
                let css = gtk::CssProvider::new();
                css.load_from_data(&format!("@define-color card_fg_color {foreground}; .packlift-games-banner, .packlift-mobile-banner {{ color:white; }} {CARD_TEXT_CSS}"));
                gtk::style_context_add_provider_for_display(
                    &display,
                    &css,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
                for section in ["packlift-games-banner", "packlift-mobile-banner"] {
                    let banner = gtk::Box::new(gtk::Orientation::Vertical, 0);
                    banner.add_css_class(section);
                    let card = gtk::Button::new();
                    card.add_css_class("packlift-store-card");
                    card.add_css_class("packlift-showcase-card");
                    banner.append(&card);
                    for class in ["heading", "dim-label"] {
                        let label = home_label("Heroic", class);
                        card.set_child(Some(&label));
                        assert_eq!(label.style_context().color().red(), expected);
                    }
                }
                gtk::style_context_remove_provider_for_display(&display, &css);
            }
        });
    }

    #[test]
    fn gnome_appearance_only_prefers_dark_on_explicit_request() {
        assert_eq!(
            desktop_scheme("'prefer-dark'\n"),
            adw::ColorScheme::PreferDark
        );
        for value in ["default", "'prefer-light'", ""] {
            assert_eq!(desktop_scheme(value), adw::ColorScheme::Default);
        }
    }

    #[test]
    fn library_leaves_compact_installer_size_and_preserves_user_resize() {
        with_gtk_test(|| {
            let fixture = fixture();
            let window = &fixture.window;
            configure_main_window(window);
            assert!(window.is_resizable());
            assert_eq!(window.default_size(), (1120, 760));
            assert_eq!(window.width_request(), 820);
            window.set_default_size(940, 660);
            configure_main_window(window);
            assert_eq!(window.default_size(), (940, 660));
            window.close();
        });
    }

    #[test]
    fn package_install_success_uses_a_compact_window() {
        with_gtk_test(|| {
            let fixture = fixture();
            show_success(
                &fixture.app,
                &fixture.window,
                &serde_json::json!({"name": "Example program", "method": "native"}),
            );

            assert_eq!(fixture.window.default_size(), (640, 480));
            assert!(!fixture.window.is_resizable());
            fixture.window.close();
        });
    }

    fn find_install_button(widget: &gtk::Widget) -> Option<gtk::Button> {
        if let Some(button) = widget
            .downcast_ref::<gtk::Button>()
            .filter(|button| button.label().as_deref() == Some(tr("Install")))
        {
            return Some(button.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if let Some(button) = find_install_button(&widget) {
                return Some(button);
            }
            child = widget.next_sibling();
        }
        None
    }
}

#[cfg(test)]
mod appimage_folder_settings_tests {
    use super::*;

    fn has_folder_picker(widget: &gtk::Widget) -> bool {
        if widget.downcast_ref::<gtk::Button>().is_some_and(|button| {
            button.tooltip_text().as_deref() == Some(tr("Choose an AppImage folder…"))
        }) {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if has_folder_picker(&widget) {
                return true;
            }
            child = widget.next_sibling();
        }
        false
    }

    #[test]
    fn appimage_folder_setting_shows_a_persisted_path_and_folder_picker() {
        with_gtk_test(|| {
            let app = adw::Application::builder()
                .application_id("io.github.luis_gustavo_git_hub.Packlift.SettingsTest")
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let window = adw::ApplicationWindow::builder().application(&app).build();
            let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let row = append_appimage_folder_setting(&window, &content, "/home/test/Apps");
            assert_eq!(row.text(), "/home/test/Apps");
            assert_eq!(row.title(), tr("Folder for new AppImages (optional)"));
            assert!(has_folder_picker(&content.clone().upcast::<gtk::Widget>()));
            assert!(row.parent().is_some());
            window.close();
        });
    }
}

#[cfg(test)]
mod windows_shortcut_command_tests {
    use super::{valid_windows_program_id, windows_launch_id_from_args};

    #[test]
    fn desktop_shortcut_arguments_resolve_only_safe_program_ids() {
        assert_eq!(
            windows_launch_id_from_args(&[
                "packlift".into(),
                "--launch-windows".into(),
                "game-123".into(),
            ])
            .as_deref(),
            Some("game-123")
        );
        assert_eq!(
            windows_launch_id_from_args(&["packlift".into(), "--launch-windows=game_123".into(),])
                .as_deref(),
            Some("game_123")
        );
        assert!(windows_launch_id_from_args(&[
            "packlift".into(),
            "--launch-windows".into(),
            "../game".into(),
        ])
        .is_none());
        assert!(!valid_windows_program_id(""));
    }
}

#[cfg(test)]
#[test]
fn library_navigation_keeps_store_visible_until_records_arrive() {
    with_gtk_test(|| {
        let window = adw::ApplicationWindow::builder().build();
        let store = gtk::Label::new(Some("Store"));
        window.set_widget_name("packlift-store");
        window.set_content(Some(&store));
        window.present();
        let event_loop = glib::MainLoop::new(None, false);
        let done = event_loop.clone();
        let original = store.clone();
        let app = serde_json::json!({"name":"Editor","method":"native"});
        prepare_library(
            &window,
            std::future::ready(Ok(vec![app])),
            move |window, records| {
                assert_eq!(window.content(), Some(original.upcast()));
                let library = gtk::Box::new(gtk::Orientation::Vertical, 0);
                populate_library(
                    &adw::Application::builder().build(),
                    window,
                    &library,
                    records,
                );
                window.set_content(Some(&library));
                done.quit();
            },
        );
        prepare_library(&window, async { panic!("duplicate scan") }, |_, _| {
            panic!("duplicate navigation")
        });
        assert_eq!(window.content(), Some(store.upcast()));
        let timeout = event_loop.clone();
        glib::timeout_add_local_once(Duration::from_secs(4), move || timeout.quit());
        event_loop.run();
        assert!(window
            .content()
            .unwrap()
            .first_child()
            .unwrap()
            .is::<gtk::Paned>());
        window.close();
    });
}

#[cfg(test)]
#[test]
fn library_filters_show_a_recoverable_empty_state() {
    with_gtk_test(|| {
        let app = adw::Application::builder().build();
        let window = adw::ApplicationWindow::builder().build();
        let library = gtk::Box::new(gtk::Orientation::Vertical, 0);
        populate_library(
            &app,
            &window,
            &library,
            Ok(vec![serde_json::json!({
                "name":"Long application name for narrow screens", "method":"native", "version":"1.0"
            })]),
        );
        let split = library.first_child().and_downcast::<gtk::Paned>().unwrap();
        let sidebar = split.start_child().unwrap();
        let heading = sidebar.first_child().unwrap();
        let count = heading.last_child().and_downcast::<gtk::Label>().unwrap();
        let scope = heading
            .next_sibling()
            .unwrap()
            .last_child()
            .and_downcast::<gtk::DropDown>()
            .unwrap();
        let panel = split.end_child().and_downcast::<gtk::Stack>().unwrap();
        scope.set_selected(1);
        assert_eq!(count.label(), "0 / 1");
        let empty = panel
            .visible_child()
            .and_downcast::<adw::StatusPage>()
            .unwrap();
        empty
            .child()
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        assert_eq!(count.label(), "1");
        assert_eq!(panel.visible_child_name().as_deref(), Some("details"));
        for width in [760, 1120] {
            assert!(library.measure(gtk::Orientation::Vertical, width).0 > 0);
        }
        window.close();
    });
}
