use std::{
    cell::{Cell, RefCell},
    collections::{hash_map::RandomState, BTreeSet, HashMap, VecDeque},
    hash::BuildHasher,
    rc::Rc,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use adw::prelude::*;
use packlift::{
    store::{self, CatalogApp, CatalogIcon, CatalogSearch, Destination, Remote, Screenshot},
    system::Runner,
};
use serde_json::{json, Value};

use crate::{
    back_to_previous, home_label, i18n::tr, page_navigation, page_shortcut, render_home,
    run_job_with_progress, show_host_access_dialog, text_button, PageReturn,
};

type StoreChoice = (Remote, CatalogApp);

const MAX_DISCOVERY_REQUESTS: usize = 3;
const SEARCH_DEBOUNCE_MS: u32 = 200;
// Queue waiting work outside GIO's blocking pool so category requests never
// occupy workers needed for the initial catalog and its visible icons.
static DISCOVERY_POOL: LazyLock<glib::ThreadPool> = LazyLock::new(|| {
    glib::ThreadPool::shared(Some(MAX_DISCOVERY_REQUESTS as u32)).expect("create discovery pool")
});
static ICON_POOL: LazyLock<glib::ThreadPool> =
    LazyLock::new(|| glib::ThreadPool::shared(Some(6)).expect("create icon pool"));

struct StoreView {
    window: glib::WeakRef<adw::ApplicationWindow>,
    search: gtk::SearchEntry,
    category_tiles: gtk::FlowBox,
    categories: gtk::Box,
    discover_heading: gtk::Label,
    feature: gtk::Box,
    carousel: adw::Carousel,
    list: gtk::FlowBox,
    status: gtk::Label,
    loading_screen: gtk::Box,
    loading_status: gtk::Label,
    scroll: gtk::ScrolledWindow,
    previous: gtk::Button,
    next: gtk::Button,
    page_label: gtk::Label,
    remotes: RefCell<Vec<Remote>>,
    installed: Rc<RefCell<Option<BTreeSet<String>>>>,
    catalog_search: RefCell<Option<CatalogSearch>>,
    explore_search: RefCell<Option<CatalogSearch>>,
    banners: RefCell<Vec<FeaturedApp>>,
    page_colors: RefCell<HashMap<String, usize>>,
    banner_requested: RefCell<BTreeSet<String>>,
    page: Cell<usize>,
    search_generation: Cell<u64>,
    busy: Cell<bool>,
}

#[derive(Clone)]
struct StoreSession {
    window: glib::WeakRef<adw::ApplicationWindow>,
    pages: gtk::Stack,
    search: gtk::SearchEntry,
}

thread_local! {
    static STORE_SESSIONS: RefCell<Vec<StoreSession>> = const { RefCell::new(Vec::new()) };
    static DETAIL_CACHE: RefCell<VecDeque<(String, Instant, store::AppDetails, store::FlathubFacts)>> = const { RefCell::new(VecDeque::new()) };
    static CARD_COLORS: RandomState = RandomState::new();
}

fn store_session(app: &adw::Application, window: &adw::ApplicationWindow) -> StoreSession {
    if let Some(session) = STORE_SESSIONS.with_borrow(|sessions| {
        sessions
            .iter()
            .find(|session| session.window.upgrade().as_ref() == Some(window))
            .cloned()
    }) {
        return session;
    }
    let session = create_store(app, window);
    STORE_SESSIONS.with_borrow_mut(|sessions| sessions.push(session.clone()));
    window.connect_destroy(|window| {
        STORE_SESSIONS.with_borrow_mut(|sessions| {
            sessions.retain(|session| {
                session
                    .window
                    .upgrade()
                    .is_some_and(|owner| owner != *window)
            });
        });
    });
    session
}

fn main_pages(store: &impl IsA<gtk::Widget>) -> gtk::Stack {
    let pages = gtk::Stack::builder()
        .hhomogeneous(false)
        .vhomogeneous(false)
        .transition_duration(230)
        .build();
    pages.add_named(store, Some("store"));
    pages
}

fn navigate(window: &adw::ApplicationWindow, pages: &gtk::Stack, library: bool) {
    let (page, title, direction) = if library {
        (
            "library",
            tr("Library"),
            gtk::StackTransitionType::SlideRight,
        )
    } else {
        ("store", tr("Store"), gtk::StackTransitionType::SlideLeft)
    };
    window.set_widget_name(&format!("packlift-{page}"));
    window.set_title(Some(title));
    pages.set_visible_child_full(page, direction);
    if window.content().as_ref() != Some(pages.upcast_ref::<gtk::Widget>()) {
        window.set_content(Some(pages));
    }
}

pub(super) fn show_library(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    toolbar: &adw::ToolbarView,
) {
    let pages = store_session(app, window).pages;
    if let Some(previous) = pages.child_by_name("library") {
        pages.remove(&previous);
    }
    pages.add_named(toolbar, Some("library"));
    navigate(window, &pages, true);
}

pub(super) fn show(app: &adw::Application, window: &adw::ApplicationWindow) {
    if !packlift::system::host_access_available() {
        show_host_access_dialog(window);
        return;
    }
    let session = store_session(app, window);
    navigate(window, &session.pages, false);
    window.present();
    session.search.grab_focus();
}

pub(super) fn show_search(app: &adw::Application, window: &adw::ApplicationWindow, query: &str) {
    show(app, window);
    if window.widget_name() == "packlift-store" {
        store_session(app, window).search.set_text(query);
    }
}

pub(super) fn show_search_result(
    application: &adw::Application,
    window: &adw::ApplicationWindow,
    candidate: &CatalogApp,
) {
    show(application, window);
    if window.widget_name() == "packlift-store" {
        show_app(
            window,
            &store::flathub_remote(Destination::User),
            candidate,
            app_color(&candidate.id),
        );
    }
}

fn favorites_path() -> std::path::PathBuf {
    packlift::system::packlift_data_dir().join("store-favorites.json")
}

fn read_favorites() -> packlift::core::Result<Vec<CatalogApp>> {
    match std::fs::read(favorites_path()) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn set_favorite_icon(button: &gtk::Button, saved: bool) {
    let (icon, label) = if saved {
        ("starred-symbolic", tr("Remove from favorites"))
    } else {
        ("non-starred-symbolic", tr("Add to favorites"))
    };
    button.set_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
}

fn style_favorite_button(button: &gtk::Button) {
    button.add_css_class("flat");
    button.add_css_class("circular");
    button.set_size_request(36, 36);
    button.set_valign(gtk::Align::Center);
}

fn favorite_button(app: &CatalogApp, window: &adw::ApplicationWindow) -> gtk::Button {
    let button = gtk::Button::new();
    style_favorite_button(&button);
    let candidate = app.id.clone();
    button.connect_map(move |button| {
        let saved = read_favorites().is_ok_and(|apps| apps.iter().any(|app| app.id == candidate));
        set_favorite_icon(button, saved);
    });

    let app = app.clone();
    let owner = window.downgrade();
    button.connect_clicked(move |button| {
        let result = (|| -> packlift::core::Result<bool> {
            let mut apps = read_favorites()?;
            let local = if let Some(index) = apps.iter().position(|item| item.id == app.id) {
                apps.remove(index);
                false
            } else {
                apps.push(app.clone());
                true
            };
            std::fs::create_dir_all(packlift::system::packlift_data_dir())?;
            glib::file_set_contents(favorites_path(), &serde_json::to_vec(&apps)?)
                .map_err(|error| packlift::core::PackliftError::Message(error.to_string()))?;
            Ok(local)
        })();
        match result {
            Ok(local) => set_favorite_icon(button, local),
            Err(error) => {
                if let Some(window) = owner.upgrade() {
                    crate::show_error(&window, &error.to_string());
                }
            }
        }
    });
    button
}

fn show_favorites(window: &adw::ApplicationWindow) {
    let (toolbar, header) =
        detail_page_toolbar(window, tr("Favorites"), PageReturn::capture(window));
    let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
    body.set_margin_top(18);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let account_title = home_label(tr("Flathub favorites"), "title-3");
    account_title.set_hexpand(true);
    controls.append(&account_title);
    let account = gtk::LinkButton::with_label(
        "https://flathub.org/my-flathub",
        tr("Open Flathub in Browser"),
    );
    controls.append(&account);
    body.append(&controls);
    body.append(&home_label(tr("Saved on this device"), "title-3"));
    let status = home_label("", "dim-label");
    body.append(&status);
    let tiles = discovery_grid();
    body.append(&tiles);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(
            &adw::Clamp::builder()
                .maximum_size(1180)
                .child(&body)
                .build(),
        )
        .build();
    toolbar.set_content(Some(&scroll));
    crate::updates_ui::attach(&toolbar, &header, window);

    let owner = window.downgrade();
    toolbar.connect_map(move |_| {
        tiles.remove_all();
        match read_favorites() {
            Ok(mut apps) => {
                apps.sort_by_cached_key(|app| app.name.to_lowercase());
                status.set_visible(apps.is_empty());
                status.set_text(tr("No favorites yet"));
                for app in apps {
                    let color = app_color(&app.id);
                    tiles.append(&app_card(
                        &owner,
                        store::flathub_remote(Destination::User),
                        app,
                        color,
                    ));
                }
            }
            Err(error) => {
                status.set_visible(true);
                status.set_text(&error.to_string());
            }
        }
    });
    window.set_widget_name("packlift-store-favorites");
    window.set_title(Some(tr("Favorites")));
    window.set_content(Some(&toolbar));
}

fn create_store(app: &adw::Application, window: &adw::ApplicationWindow) -> StoreSession {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(tr("Store"), "")));
    let home = window.downgrade();
    let application = app.downgrade();
    page_navigation(
        &toolbar,
        &header,
        tr("Library"),
        "view-grid-symbolic",
        move || {
            if let (Some(app), Some(window)) = (application.upgrade(), home.upgrade()) {
                let pages = store_session(&app, &window).pages;
                if pages.child_by_name("library").is_some() {
                    navigate(&window, &pages, true);
                } else {
                    render_home(&app, &window);
                }
            }
        },
    );
    toolbar.add_top_bar(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
    for (orientation, margin) in [
        (gtk::Orientation::Horizontal, 20),
        (gtk::Orientation::Vertical, 16),
    ] {
        if orientation == gtk::Orientation::Horizontal {
            body.set_margin_start(margin);
            body.set_margin_end(margin);
        } else {
            body.set_margin_top(margin);
            body.set_margin_bottom(margin);
        }
    }
    let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(tr("Search the store")));
    search.update_property(&[gtk::accessible::Property::Label(tr("Search the store"))]);
    search.set_hexpand(true);
    search.set_search_delay(SEARCH_DEBOUNCE_MS);
    search_row.append(&search);
    let favorites = gtk::Button::from_icon_name("starred-symbolic");
    favorites.set_tooltip_text(Some(tr("Favorites")));
    favorites.update_property(&[gtk::accessible::Property::Label(tr("Favorites"))]);
    let owner = window.downgrade();
    favorites.connect_clicked(move |_| {
        if let Some(window) = owner.upgrade() {
            show_favorites(&window);
        }
    });
    search_row.append(&favorites);
    body.append(&search_row);

    let status = home_label("", "dim-label");
    status.set_selectable(true);
    body.append(&status);
    let (loading_screen, loading_status) = store_loading_screen();
    loading_screen.set_visible(false);
    let (feature, carousel) = store_carousel();
    let list = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(1)
        .max_children_per_line(3)
        .homogeneous(true)
        .row_spacing(10)
        .column_spacing(10)
        .build();
    let catalog = gtk::Box::new(gtk::Orientation::Vertical, 14);
    catalog.append(&feature);
    let category_tiles = discovery_grid();
    catalog.append(&category_tiles);
    body.append(&loading_screen);
    let discover_heading = home_label(tr("Trending"), "title-2");
    discover_heading.set_visible(false);
    catalog.append(&discover_heading);
    catalog.append(&list);
    let categories = gtk::Box::new(gtk::Orientation::Vertical, 22);
    catalog.append(&categories);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&catalog)
        .build();
    body.append(&scroll);
    let (_nav, previous, page_label, next) = store_pagination();
    let layout = adw::Clamp::builder()
        .maximum_size(1180)
        .tightening_threshold(1000)
        .child(&body)
        .build();
    toolbar.set_content(Some(&layout));
    crate::updates_ui::attach(&toolbar, &header, window);
    let search_target = search.downgrade();
    page_shortcut(&toolbar, "<Control>f", move || {
        if let Some(search) = search_target.upgrade() {
            search.grab_focus();
        }
    });

    let view = Rc::new(StoreView {
        window: window.downgrade(),
        search,
        category_tiles,
        categories,
        discover_heading,
        feature,
        carousel,
        list,
        status,
        loading_screen,
        loading_status,
        scroll,
        previous,
        next,
        page_label,
        remotes: RefCell::new(Vec::new()),
        installed: Rc::new(RefCell::new(None)),
        catalog_search: RefCell::new(None),
        explore_search: RefCell::new(None),
        banners: RefCell::new(Vec::new()),
        page_colors: RefCell::new(HashMap::new()),
        banner_requested: RefCell::new(BTreeSet::new()),
        page: Cell::new(1),
        search_generation: Cell::new(0),
        busy: Cell::new(false),
    });
    let weak = Rc::downgrade(&view);
    view.search.connect_search_changed(move |_| {
        if let Some(view) = weak.upgrade() {
            view.new_search();
        }
    });
    let weak = Rc::downgrade(&view);
    view.previous.connect_clicked(move |_| {
        if let Some(view) = weak.upgrade() {
            view.load_page(view.page.get().saturating_sub(1).max(1));
        }
    });
    let weak = Rc::downgrade(&view);
    view.next.connect_clicked(move |_| {
        if let Some(view) = weak.upgrade() {
            view.load_page(view.page.get() + 1);
        }
    });
    let weak = Rc::downgrade(&view);
    toolbar.connect_map(move |_| {
        if let Some(view) = weak.upgrade() {
            view.refresh_explore();
        }
    });
    let keep_alive = view.clone();
    toolbar.connect_destroy(move |_| {
        let _ = &keep_alive;
    });
    let weak = Rc::downgrade(&view);
    view.categories.connect_map(move |categories| {
        if categories.first_child().is_none() {
            if let Some(view) = weak.upgrade() {
                view.build_categories();
            }
        }
    });
    view.load_remotes();
    StoreSession {
        window: window.downgrade(),
        pages: main_pages(&toolbar),
        search: view.search.clone(),
    }
}

fn search_result_is_current(result_generation: u64, current_generation: u64) -> bool {
    result_generation == current_generation
}

fn store_loading_screen() -> (gtk::Box, gtk::Label) {
    crate::loading_screen(tr("Searching the store…"))
}

fn show_store_loading(screen: &gtk::Box, scroll: &gtk::ScrolledWindow, loading: bool) {
    screen.set_visible(loading);
    scroll.set_visible(!loading);
}

impl StoreView {
    fn set_status(&self, message: &str) {
        self.status.set_text(message);
        if self.busy.get() && self.loading_screen.is_visible() {
            self.loading_status.set_text(message);
            self.status.set_visible(false);
        } else {
            self.status.set_visible(!message.is_empty());
        }
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        if busy {
            self.previous.set_sensitive(false);
            self.next.set_sensitive(false);
        } else {
            show_store_loading(&self.loading_screen, &self.scroll, false);
            self.status.set_visible(!self.status.text().is_empty());
        }
    }

    fn load_remotes(self: &Rc<Self>) {
        self.set_busy(true);
        self.set_status(tr("Loading repositories…"));
        show_store_loading(&self.loading_screen, &self.scroll, true);
        self.loading_status.set_text(tr("Loading repositories…"));
        self.status.set_visible(false);
        self.load_installed();
        let view = self.clone();
        background(store::cached_trending, move |apps| {
            if view.busy.get()
                && view.search_generation.get() <= 1
                && view.search.text().is_empty()
                && view.list.first_child().is_none()
            {
                let remote = store::flathub_remote(Destination::User);
                let installed = view.installed.borrow();
                for app in apps {
                    if !installed.as_ref().is_some_and(|ids| ids.contains(&app.id)) {
                        let color = app_color(&app.id);
                        view.list
                            .append(&app_card(&view.window, remote.clone(), app, color));
                    }
                }
                if view.list.first_child().is_some() {
                    view.discover_heading.set_visible(true);
                    show_store_loading(&view.loading_screen, &view.scroll, false);
                }
            }
        });
        let view = self.clone();
        background(
            move || worker().and_then(|runner| store::catalog_remotes(&runner, Destination::User)),
            move |result| {
                *view.remotes.borrow_mut() =
                    result.unwrap_or_else(|_| vec![store::flathub_remote(Destination::User)]);
                view.new_search();
                view.load_system_remotes();
            },
        );
    }

    fn load_installed(self: &Rc<Self>) {
        let view = self.clone();
        background(
            move || crate::installer().and_then(|installer| installer.installed_flatpak_ids()),
            move |result| {
                let Ok(installed) = result else {
                    return;
                };
                if view.installed.borrow().as_ref() == Some(&installed) {
                    return;
                }
                *view.installed.borrow_mut() = Some(installed.clone());
                let explore = {
                    let mut current = view.catalog_search.borrow_mut();
                    let search = current.as_mut().filter(|search| search.is_explore());
                    search
                        .map(|search| search.exclude_installed(&installed))
                        .is_some()
                };
                if explore && !view.busy.get() {
                    view.load_catalog_page(view.page.get(), true);
                }
            },
        );
    }

    fn load_system_remotes(self: &Rc<Self>) {
        let view = self.clone();
        background(
            move || {
                worker().and_then(|runner| store::catalog_remotes(&runner, Destination::System))
            },
            move |result| {
                let Ok(system_remotes) = result else {
                    return;
                };
                let remotes = merge_catalog_remotes(view.remotes.borrow().clone(), system_remotes);
                let initial_len = view.remotes.borrow().len();
                if remotes.len() != initial_len {
                    *view.remotes.borrow_mut() = remotes;
                    if !view.search.text().trim().is_empty() {
                        view.new_search();
                    }
                    let remotes = view.remotes.borrow().clone();
                    if let Some(search) = view.catalog_search.borrow_mut().as_mut() {
                        search.add_remotes(&remotes);
                    }
                    if let Some(search) = view.explore_search.borrow_mut().as_mut() {
                        search.add_remotes(&remotes);
                    }
                }
            },
        );
    }

    fn refresh_explore(self: &Rc<Self>) {
        if !self
            .catalog_search
            .borrow()
            .as_ref()
            .is_some_and(CatalogSearch::is_explore)
        {
            return;
        }
        self.load_installed();
    }

    fn new_search(self: &Rc<Self>) {
        self.search_for(self.search.text().trim().to_owned());
    }

    fn search_for(self: &Rc<Self>, query: String) {
        self.search_generation
            .set(self.search_generation.get().wrapping_add(1));
        if let Some(active) = self
            .catalog_search
            .borrow_mut()
            .take()
            .filter(CatalogSearch::is_explore)
        {
            *self.explore_search.borrow_mut() = Some(active);
        }
        let explore = query.is_empty();
        let mut search = if explore {
            self.explore_search.borrow_mut().take()
        } else {
            None
        }
        .unwrap_or_else(|| CatalogSearch::new(self.remotes.borrow().clone(), query));
        if search.is_explore() {
            let installed = self.installed.borrow();
            if let Some(installed) = installed.as_ref() {
                search.exclude_installed(installed);
            }
        }
        self.list.set_visible(true);
        *self.catalog_search.borrow_mut() = Some(search);
        self.load_page(1);
    }

    fn load_page(self: &Rc<Self>, page: usize) {
        self.load_catalog_page(page, false);
    }

    fn load_catalog_page(self: &Rc<Self>, page: usize, keep_position: bool) {
        let Some(mut catalog_search) = self.catalog_search.borrow_mut().take() else {
            return;
        };
        self.set_busy(true);
        let explore = catalog_search.is_explore() && page == 1;
        self.category_tiles.set_visible(explore);
        self.categories.set_visible(explore);
        let showing_cache =
            explore && self.search_generation.get() == 1 && self.list.first_child().is_some();
        if !keep_position && !showing_cache {
            self.clear_results();
            let adjustment = self.scroll.vadjustment();
            adjustment.set_value(adjustment.lower());
            self.page_label.set_text("");
            self.set_status(tr("Searching the store…"));
            self.loading_status.set_text(tr("Searching the store…"));
            show_store_loading(&self.loading_screen, &self.scroll, true);
            self.status.set_visible(false);
        }
        let view = self.clone();
        let generation = self.search_generation.get();
        background(
            move || {
                let result = worker().and_then(|runner| catalog_search.page(&runner, page));
                (catalog_search, result)
            },
            move |(catalog_search, result)| {
                if !search_result_is_current(generation, view.search_generation.get()) {
                    return;
                }
                let mut catalog_search = catalog_search;
                catalog_search.add_remotes(&view.remotes.borrow());
                if let Some(installed) = view.installed.borrow().as_ref() {
                    catalog_search.exclude_installed(installed);
                }
                *view.catalog_search.borrow_mut() = Some(catalog_search);
                view.set_busy(false);
                match result {
                    Ok(mut results) => {
                        if explore {
                            if let Some(installed) = view.installed.borrow().as_ref() {
                                results.apps.retain(|(_, app)| !installed.contains(&app.id));
                            }
                        }
                        let replacing = view.list.first_child().is_some();
                        if keep_position || replacing {
                            view.clear_results();
                        }
                        view.page.set(page);
                        if !keep_position {
                            let adjustment = view.scroll.vadjustment();
                            adjustment.set_value(adjustment.lower());
                        }
                        view.previous.set_sensitive(page > 1);
                        view.next.set_sensitive(results.has_next);
                        view.page_label
                            .set_text(&tr("Page {number}").replace("{number}", &page.to_string()));
                        view.set_status(if results.apps.is_empty() {
                            tr("No apps match this search.")
                        } else {
                            ""
                        });
                        let first_color = results
                            .apps
                            .first()
                            .map_or(0, |(_, app)| app_color(&app.id));
                        *view.page_colors.borrow_mut() = results
                            .apps
                            .iter()
                            .enumerate()
                            .map(|(index, (_, app))| {
                                (app.id.clone(), (first_color + 5 * index) % APP_COLORS.len())
                            })
                            .collect();
                        view.discover_heading
                            .set_visible(explore && !results.apps.is_empty());
                        let featured_id = if explore {
                            let featured = view.render_banner(&results.apps);
                            view.prepare_banner(&results.apps);
                            featured
                        } else {
                            None
                        };
                        let first_icons = results
                            .apps
                            .iter()
                            .take(12)
                            .filter_map(|(_, app)| Some((app.icon.clone()?, app.id.clone())))
                            .collect();
                        for (remote, app) in results.apps {
                            if featured_id.as_deref() != Some(app.id.as_str()) {
                                let color = view.page_colors.borrow()[&app.id];
                                view.list
                                    .append(&app_card(&view.window, remote, app, color));
                            }
                        }
                        if explore && !keep_position && !replacing {
                            view.reveal_first_page(generation, first_icons);
                        }
                    }
                    Err(error) => {
                        view.page.set(page);
                        view.previous.set_sensitive(page > 1);
                        view.set_status(&error.to_string());
                    }
                }
            },
        );
    }

    fn reveal_first_page(self: &Rc<Self>, generation: u64, keys: Vec<IconKey>) {
        let pending = move || {
            ICONS.with_borrow(|icons| keys.iter().any(|key| icons.pending.contains_key(key)))
        };
        if !pending() {
            return;
        }
        show_store_loading(&self.loading_screen, &self.scroll, true);
        let view = Rc::downgrade(self);
        let start = Instant::now();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(view) = view.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if view.search_generation.get() != generation || view.busy.get() {
                return glib::ControlFlow::Break;
            }
            if pending() && start.elapsed() < Duration::from_millis(150) {
                return glib::ControlFlow::Continue;
            }
            show_store_loading(&view.loading_screen, &view.scroll, false);
            glib::ControlFlow::Break
        });
    }

    fn clear_results(&self) {
        self.list.remove_all();
        let slides: Vec<_> = (0..self.carousel.n_pages())
            .map(|index| self.carousel.nth_page(index))
            .collect();
        for slide in slides {
            self.carousel.remove(&slide);
        }
        self.feature.set_visible(false);
        self.discover_heading.set_visible(false);
    }

    fn build_categories(&self) {
        let remote = store::flathub_remote(Destination::User);
        let window = &self.window;
        for &(key, title, icon, style) in CATEGORY_TILES {
            self.category_tiles.append(&store_category_tile(
                window, &remote, key, title, icon, style,
            ));
        }
        for (index, (key, label)) in [
            ("category/Office", "Productivity"),
            ("daily", "App of the Day"),
            ("category/Graphics", "Graphics & Photography"),
            ("category/AudioVideo", "Audio & Video"),
            ("mobile", "Apps for phones and tablets"),
            ("category/Education", "Education"),
            ("category/Network", "Networking"),
            ("category/Game", "Games and emulators"),
            ("category/Development", "Developer Tools"),
            ("category/Science", "Science"),
            ("category/System", "System"),
            ("category/Utility", "Utilities"),
            ("recently-updated", "New & Updated"),
        ]
        .into_iter()
        .enumerate()
        {
            let section = gtk::Box::new(gtk::Orientation::Vertical, 12);
            self.categories.append(&section);
            section.set_visible(false);
            section.append(&home_label(tr(label), "title-2"));
            if key == "daily" {
                load_daily_feature(&section, window, &remote);
                continue;
            }
            if key == "category/Game" {
                section.add_css_class("packlift-games-banner");
                let games = gtk::Stack::new();
                games.set_transition_type(gtk::StackTransitionType::Crossfade);
                games.set_transition_duration(150);
                // Keep a stable height as the four grids finish out of order.
                games.set_vhomogeneous(true);
                let switcher = gtk::StackSwitcher::new();
                switcher.set_stack(Some(&games));
                switcher.set_halign(gtk::Align::Start);
                section.append(&switcher);
                section.append(&games);
                for (tab, (id, title, collection)) in [
                    ("games", "Games", key),
                    (
                        "emulators",
                        "Emulators",
                        "category/Game/subcategories?subcategory=Emulator",
                    ),
                    ("launchers", "Launchers", "game-launchers"),
                    (
                        "tools",
                        "Game tools",
                        "category/Game/subcategories?subcategory=GameTool",
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
                    games.add_titled(&panel, Some(id), tr(title));
                    load_discovery_grid(
                        &section,
                        &panel,
                        window,
                        &remote,
                        &self.installed,
                        (collection, title),
                        index + tab,
                    );
                }
            } else {
                if key == "mobile" {
                    section.add_css_class("packlift-mobile-banner");
                }
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
                section.append(&panel);
                load_discovery_grid(
                    &section,
                    &panel,
                    window,
                    &remote,
                    &self.installed,
                    (key, label),
                    index,
                );
            }
        }
        self.categories.append(&other_categories(window));
    }

    fn prepare_banner(self: &Rc<Self>, apps: &[StoreChoice]) {
        if !should_show_featured_banner(apps.len()) {
            return;
        }
        let mut requested = self.banner_requested.borrow_mut();
        if requested.len() >= 6 && self.carousel.n_pages() > 0 {
            return;
        }
        for (remote, app) in apps
            .iter()
            .filter(|(_, app)| requested.insert(app.id.clone()))
            .take(6)
            .cloned()
        {
            let view = Rc::downgrade(self);
            background(
                move || {
                    let runner = worker().ok()?;
                    let details = store::app_details(&runner, &remote, &app).ok()?;
                    let (bytes, caption) =
                        details.screenshots.into_iter().take(2).find_map(|shot| {
                            store::screenshot_bytes(&runner, &shot.url)
                                .ok()
                                .map(|bytes| (bytes, shot.caption))
                        })?;
                    Some((remote, app, bytes, caption))
                },
                move |result| {
                    let (Some(view), Some((remote, app, bytes, caption))) =
                        (view.upgrade(), result)
                    else {
                        return;
                    };
                    let stream =
                        gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
                    let Ok(image) = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
                        &stream,
                        1440,
                        1440,
                        true,
                        gio::Cancellable::NONE,
                    ) else {
                        return;
                    };
                    let banner = FeaturedApp {
                        remote,
                        app,
                        image: gtk::gdk::Texture::for_pixbuf(&image),
                        caption,
                    };
                    if !view.busy.get()
                        && view.page.get() == 1
                        && view
                            .catalog_search
                            .borrow()
                            .as_ref()
                            .is_some_and(CatalogSearch::is_explore)
                        && flow_box_child_count(&view.list) > 24
                        && view.carousel.n_pages() < 4
                    {
                        let mut child = view.list.first_child();
                        while let Some(row) = child {
                            if row
                                .downcast_ref::<gtk::FlowBoxChild>()
                                .and_then(gtk::FlowBoxChild::child)
                                .is_some_and(|card| card.widget_name() == banner.app.id)
                            {
                                if view.carousel.n_pages() == 0 {
                                    view.list.remove(&row);
                                }
                                view.append_banner(&banner);
                                break;
                            }
                            child = row.next_sibling();
                        }
                    }
                    view.banners.borrow_mut().push(banner);
                },
            );
        }
    }

    fn append_banner(&self, banner: &FeaturedApp) {
        let color = self.page_colors.borrow()[&banner.app.id];
        self.carousel
            .append(&featured_app(&self.window, banner, color));
        self.feature.set_visible(true);
    }

    fn render_banner(&self, apps: &[StoreChoice]) -> Option<String> {
        if !should_show_featured_banner(apps.len()) {
            return None;
        }
        let banners = self.banners.borrow();
        let mut first = None;
        for banner in banners
            .iter()
            .filter(|banner| apps.iter().any(|(_, app)| app.id == banner.app.id))
            .take(4)
        {
            first.get_or_insert_with(|| banner.app.id.clone());
            self.append_banner(banner);
        }
        first
    }
}

fn should_show_featured_banner(app_count: usize) -> bool {
    app_count > 24
}

fn store_pagination() -> (gtk::Box, gtk::Button, gtk::Label, gtk::Button) {
    let nav = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    nav.set_halign(gtk::Align::Center);
    nav.add_css_class("packlift-store-pagination");
    let previous = gtk::Button::from_icon_name("go-previous-symbolic");
    let next = gtk::Button::from_icon_name("go-next-symbolic");
    for (button, label) in [(&previous, tr("Previous")), (&next, tr("Next"))] {
        button.add_css_class("flat");
        button.set_tooltip_text(Some(label));
        button.update_property(&[gtk::accessible::Property::Label(label)]);
    }
    let page = home_label("", "dim-label");
    page.add_css_class("caption");
    page.set_halign(gtk::Align::Center);
    nav.append(&previous);
    nav.append(&page);
    nav.append(&next);
    (nav, previous, page, next)
}

fn discovery_grid() -> gtk::FlowBox {
    gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(1)
        .max_children_per_line(3)
        .homogeneous(true)
        .row_spacing(10)
        .column_spacing(10)
        .build()
}

fn flow_box_child_count(list: &gtk::FlowBox) -> usize {
    let mut count = 0;
    while list.child_at_index(count).is_some() {
        count += 1;
    }
    count as usize
}

const CATEGORY_TILES: &[(&str, &str, &str, &str)] = &[
    (
        "category/Graphics",
        "Create",
        "applications-graphics-symbolic",
        "create",
    ),
    (
        "category/Office",
        "Work",
        "x-office-document-symbolic",
        "work",
    ),
    (
        "category/Game",
        "Play",
        "applications-games-symbolic",
        "play",
    ),
    (
        "social-apps",
        "Socialize",
        "chat-message-new-symbolic",
        "socialize",
    ),
    (
        "category/Education",
        "Learn",
        "accessories-dictionary-symbolic",
        "learn",
    ),
    (
        "category/Development",
        "Develop",
        "applications-engineering-symbolic",
        "develop",
    ),
];

fn collection_loading_screen(collection: &str, title: &str) -> gtk::Box {
    let loading = gtk::Box::new(gtk::Orientation::Vertical, 16);
    loading.set_halign(gtk::Align::Center);
    loading.set_valign(gtk::Align::Center);
    loading.set_vexpand(true);
    loading.set_margin_top(36);
    loading.set_margin_bottom(36);
    let (icon, style) = CATEGORY_TILES
        .iter()
        .find(|tile| tile.0 == collection)
        .map(|tile| (tile.2, tile.3))
        .unwrap_or(("view-grid-symbolic", "create"));
    let badge = gtk::Image::from_icon_name(icon);
    badge.set_halign(gtk::Align::Center);
    badge.set_pixel_size(44);
    badge.add_css_class("packlift-category-loading");
    badge.add_css_class(&format!("packlift-store-category-{style}"));
    loading.append(&badge);
    let heading = gtk::Label::new(Some(title));
    heading.add_css_class("title-1");
    heading.set_wrap(true);
    heading.set_justify(gtk::Justification::Center);
    loading.append(&heading);
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_halign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(20, 20);
    spinner.add_css_class("accent");
    spinner.start();
    line.append(&spinner);
    line.append(&home_label(tr("Loading apps…"), "dim-label"));
    loading.append(&line);
    loading
}

fn store_category_tile(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    remote: &Remote,
    collection: &'static str,
    title: &'static str,
    icon: &str,
    style: &str,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("packlift-store-category");
    button.add_css_class(&format!("packlift-store-category-{style}"));
    button.set_hexpand(true);
    button.set_size_request(-1, 68);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.set_halign(gtk::Align::Center);
    let icon_well = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    icon_well.add_css_class("packlift-store-category-icon-well");
    icon_well.set_size_request(40, 40);
    icon_well.set_halign(gtk::Align::Center);
    icon_well.set_valign(gtk::Align::Center);
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(23);
    image.set_hexpand(true);
    image.set_vexpand(true);
    image.add_css_class("packlift-store-category-icon");
    icon_well.append(&image);
    content.append(&icon_well);
    let label = gtk::Label::new(Some(tr(title)));
    label.add_css_class("heading");
    label.set_single_line_mode(true);
    content.append(&label);
    button.set_child(Some(&content));
    let (window, remote) = (window.clone(), remote.clone());
    button.connect_clicked(move |_| {
        if let Some(window) = window.upgrade() {
            show_collection(&window, &remote, collection, tr(title));
        }
    });
    button
}

// Reuse the actual first page used by the home grid, including searches
// that cannot use the GET response cache. Never cache failures or empty pages.
fn category_page(
    collection: &'static str,
    page: usize,
    fetch: impl FnOnce() -> crate::Result<store::CatalogPage>,
) -> crate::Result<store::CatalogPage> {
    type Pages = HashMap<&'static str, (Instant, store::CatalogPage)>;
    static FIRST_PAGES: LazyLock<std::sync::Mutex<Pages>> = LazyLock::new(Default::default);
    if page != 1 {
        return fetch();
    }
    if let Ok(mut cache) = FIRST_PAGES.lock() {
        cache.retain(|_, (time, _)| time.elapsed() < Duration::from_secs(600));
        if let Some((_, cached)) = cache.get(collection) {
            return Ok(cached.clone());
        }
    }
    let result = fetch()?;
    if !result.apps.is_empty() {
        if let Ok(mut cache) = FIRST_PAGES.lock() {
            cache.insert(collection, (Instant::now(), result.clone()));
        }
    }
    Ok(result)
}

fn load_discovery_grid(
    section: &gtk::Box,
    panel: &gtk::Box,
    window: &glib::WeakRef<adw::ApplicationWindow>,
    remote: &Remote,
    installed: &Rc<RefCell<Option<BTreeSet<String>>>>,
    (collection, title): (&'static str, &'static str),
    color_offset: usize,
) {
    let (tile_owner, tile_remote, installed) = (window.clone(), remote.clone(), installed.clone());
    let more = text_button(tr("More"));
    more.add_css_class("pill");
    more.set_halign(gtk::Align::Center);
    more.set_visible(false);
    let accessible = tr("More in {category}").replace("{category}", tr(title));
    more.update_property(&[gtk::accessible::Property::Label(&accessible)]);
    let (window, remote) = (window.clone(), remote.clone());
    more.connect_clicked(move |_| {
        if let Some(window) = window.upgrade() {
            show_collection(&window, &remote, collection, tr(title));
        }
    });
    load_discovery_preview(
        section,
        panel,
        move || {
            Ok(category_page(collection, 1, || {
                store::discovery_page(&worker()?, collection, 1)
            })?
            .apps)
        },
        move |apps| {
            let tiles = discovery_grid();
            let featured = collection == "mobile"
                || collection == "game-launchers"
                || collection.starts_with("category/Game");
            if featured {
                tiles.set_row_spacing(14);
                tiles.set_column_spacing(14);
            }
            let installed = installed.borrow();
            let is_installed =
                |app: &CatalogApp| installed.as_ref().is_some_and(|ids| ids.contains(&app.id));
            let (already_installed, mut recommended): (Vec<_>, Vec<_>) =
                apps.into_iter().partition(is_installed);
            recommended.extend(already_installed);
            if recommended.is_empty() {
                return None;
            }
            for (position, app) in recommended.into_iter().take(6).enumerate() {
                let color = (color_offset * 7 + position * 5) % APP_COLORS.len();
                tiles.append(&catalog_app_card(
                    &tile_owner,
                    tile_remote.clone(),
                    app,
                    color,
                    featured,
                ));
            }
            Some(tiles.upcast())
        },
        Some(more.clone()),
    );
    panel.append(&more);
}

fn load_discovery_preview<T: Send + 'static>(
    section: &gtk::Box,
    panel: &gtk::Box,
    fetch: impl Fn() -> crate::Result<T> + Send + Sync + 'static,
    render: impl Fn(T) -> Option<gtk::Widget> + 'static,
    more: Option<gtk::Button>,
) {
    // Hiding a GtkStack child removes it from the switcher's selection model.
    // Keep tab pages selectable and hide only the surrounding category.
    let tab = panel
        .parent()
        .is_some_and(|parent| parent.is::<gtk::Stack>());
    if !tab {
        panel.set_visible(false);
    }
    let section = section.downgrade();
    let panel_widget = panel.downgrade();
    let preview = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let status = home_label(tr("Loading apps…"), "dim-label");
    let retry = text_button(tr("Try again"));
    retry.set_halign(gtk::Align::Start);
    retry.set_visible(false);
    preview.append(&status);
    preview.append(&retry);
    panel.append(&preview);

    let fetch = Arc::new(fetch);
    let render = Rc::new(render);
    let more = more.map(|button| button.downgrade());
    let busy = Rc::new(Cell::new(false));
    let settled = Rc::new(Cell::new(false));
    let retry_delay = Rc::new(Cell::new(4_u64));
    let load = Rc::new({
        let (preview, status, retry) = (preview.downgrade(), status.downgrade(), retry.downgrade());
        move || {
            let (Some(preview), Some(status), Some(retry)) =
                (preview.upgrade(), status.upgrade(), retry.upgrade())
            else {
                return;
            };
            if settled.get() || busy.replace(true) {
                return;
            }
            set_discovery_preview_state(DiscoveryPreviewState::Loading, &status, &retry, None);
            let fetch = fetch.clone();
            let render = render.clone();
            let more = more.clone();
            let busy = busy.clone();
            let settled = settled.clone();
            let retry_delay = retry_delay.clone();
            let section = section.clone();
            let panel_widget = panel_widget.clone();
            let (preview, status, retry) =
                (preview.downgrade(), status.downgrade(), retry.downgrade());
            glib::MainContext::default().spawn_local(async move {
                let result = match DISCOVERY_POOL.push_future(move || fetch()) {
                    Ok(job) => job.await.ok().and_then(Result::ok),
                    Err(_) => None,
                };
                busy.set(false);
                let (Some(preview), Some(status), Some(retry)) =
                    (preview.upgrade(), status.upgrade(), retry.upgrade())
                else {
                    return;
                };
                if let Some(data) = result {
                    if let Some(content) = render(data) {
                        settled.set(true);
                        let more = more.as_ref().and_then(glib::WeakRef::upgrade);
                        set_discovery_preview_state(
                            DiscoveryPreviewState::Loaded,
                            &status,
                            &retry,
                            more.as_ref(),
                        );
                        preview.append(&content);
                        if let (Some(panel), Some(section)) =
                            (panel_widget.upgrade(), section.upgrade())
                        {
                            panel.set_visible(true);
                            section.set_visible(true);
                        }
                    } else {
                        let more = more.as_ref().and_then(glib::WeakRef::upgrade);
                        set_discovery_preview_state(
                            DiscoveryPreviewState::Empty,
                            &status,
                            &retry,
                            more.as_ref(),
                        );
                        if tab {
                            retry.set_visible(true);
                            if let Some(section) = section.upgrade() {
                                section.set_visible(true);
                            }
                        } else {
                            settled.set(true);
                        }
                    }
                } else {
                    let more = more.as_ref().and_then(glib::WeakRef::upgrade);
                    set_discovery_preview_state(
                        DiscoveryPreviewState::Loading,
                        &status,
                        &retry,
                        more.as_ref(),
                    );
                    if tab {
                        retry.set_visible(true);
                    }
                    let delay = retry_delay.get();
                    retry_delay.set((delay * 2).min(120));
                    schedule_category_retry_after(&retry, Duration::from_secs(delay));
                }
            });
        }
    });
    // Hidden sections cannot receive a map signal. Start their work now.
    load();
    retry.connect_clicked(move |_| load());
}

#[derive(Clone, Copy)]
enum DiscoveryPreviewState {
    Loading,
    Loaded,
    Empty,
}

fn set_discovery_preview_state(
    state: DiscoveryPreviewState,
    status: &gtk::Label,
    retry: &gtk::Button,
    more: Option<&gtk::Button>,
) {
    match state {
        DiscoveryPreviewState::Loading => {
            status.set_text(tr("Loading apps…"));
            status.set_visible(true);
            retry.set_visible(false);
            if let Some(more) = more {
                more.set_visible(false);
            }
        }
        DiscoveryPreviewState::Loaded => {
            status.set_visible(false);
            retry.set_visible(false);
            if let Some(more) = more {
                more.set_visible(true);
            }
        }
        DiscoveryPreviewState::Empty => {
            status.set_text(tr("No apps found in this category."));
            status.set_visible(true);
            retry.set_visible(false);
            if let Some(more) = more {
                more.set_visible(false);
            }
        }
    }
}

#[cfg(test)]
mod discovery_preview_tests {
    use super::*;

    #[test]
    fn hidden_preview_starts_without_mapping_and_reveals_only_populated_content() {
        crate::with_gtk_test(|| {
            let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let event_loop = glib::MainLoop::new(None, false);
            let done = event_loop.clone();
            load_discovery_preview(
                &section,
                &section,
                || Ok(()),
                move |()| {
                    done.quit();
                    Some(gtk::Label::new(Some("Editor")).upcast())
                },
                None,
            );
            assert!(!section.is_visible());
            let timeout = event_loop.clone();
            glib::timeout_add_local_once(Duration::from_secs(2), move || timeout.quit());
            event_loop.run();
            assert!(section.is_visible());
        });
    }

    #[test]
    fn game_tabs_remain_selectable_while_their_grids_load() {
        crate::with_gtk_test(|| {
            let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
            section.set_visible(false);
            let stack = gtk::Stack::new();
            section.append(&stack);
            let tabs = ["games", "emulators", "launchers", "tools"];
            let event_loop = glib::MainLoop::new(None, false);
            let count = Rc::new(Cell::new(0));
            for tab in tabs {
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
                stack.add_titled(&panel, Some(tab), tab);
                let count = count.clone();
                let done = event_loop.clone();
                load_discovery_preview(
                    &section,
                    &panel,
                    move || Ok(tab),
                    move |name| {
                        let grid = discovery_grid();
                        grid.append(&gtk::Button::with_label(name));
                        count.set(count.get() + 1);
                        if count.get() == 4 {
                            done.quit();
                        }
                        Some(grid.upcast())
                    },
                    None,
                );
            }
            stack.set_visible_child_name("tools");
            assert_eq!(stack.visible_child_name().as_deref(), Some("tools"));
            let timeout = event_loop.clone();
            glib::timeout_add_local_once(Duration::from_secs(4), move || timeout.quit());
            event_loop.run();
            assert_eq!(count.get(), 4);
            assert_eq!(stack.visible_child_name().as_deref(), Some("tools"));
            for tab in tabs {
                stack.set_visible_child_name(tab);
                let grid = stack
                    .visible_child()
                    .unwrap()
                    .first_child()
                    .unwrap()
                    .last_child()
                    .and_downcast::<gtk::FlowBox>()
                    .unwrap();
                let button = grid
                    .child_at_index(0)
                    .unwrap()
                    .child()
                    .and_downcast::<gtk::Button>()
                    .unwrap();
                assert_eq!(button.label().as_deref(), Some(tab));
            }
        });
    }

    #[test]
    fn queued_appstream_icon_replaces_fallback_without_waiting_for_map() {
        crate::with_gtk_test(|| {
            let root =
                std::env::temp_dir().join(format!("packlift-queued-icons-{}", std::process::id()));
            std::fs::create_dir_all(root.join("128x128")).unwrap();
            let id = "org.example.Queued";
            std::fs::write(
                root.join("128x128/org.example.Queued.png"),
                include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png"),
            )
            .unwrap();
            let app = CatalogApp {
                id: id.into(),
                name: id.into(),
                summary: String::new(),
                reference: id.into(),
                icon: Some(CatalogIcon::AppStream(root.clone())),
            };
            let image = catalog_icon(&app, 40);
            let initial = image.paintable();
            let deadline = Instant::now() + Duration::from_secs(4);
            let context = glib::MainContext::default();
            while image.paintable() == initial && Instant::now() < deadline {
                context.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_ne!(image.paintable(), initial);
            assert_eq!(image.paintable(), catalog_icon(&app, 64).paintable());
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn catalog_png_replaces_the_placeholder_at_card_size() {
        crate::with_gtk_test(|| {
            let png = include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png");
            let texture = decode_catalog_icon(png.to_vec()).unwrap();
            let image = gtk::Image::from_icon_name("application-x-executable-symbolic");
            paint_icon(&image, &texture, 40);
            assert_eq!(image.pixel_size(), 40);
            assert_eq!(
                image.paintable().unwrap().intrinsic_width(),
                texture.width()
            );
        });
    }

    #[test]
    fn loading_hides_the_catalog_until_the_request_finishes() {
        crate::with_gtk_test(|| {
            let (screen, _) = store_loading_screen();
            let scroll = gtk::ScrolledWindow::new();
            for loading in [true, false] {
                show_store_loading(&screen, &scroll, loading);
                assert_eq!(screen.is_visible(), loading);
                assert_eq!(scroll.is_visible(), !loading);
            }
        });
    }

    #[test]
    fn preview_loading_keeps_retry_hidden_until_results_arrive() {
        crate::with_gtk_test(|| {
            let status = gtk::Label::new(None);
            let retry = gtk::Button::with_label("Try again");
            let more = gtk::Button::with_label("More");

            set_discovery_preview_state(
                DiscoveryPreviewState::Loading,
                &status,
                &retry,
                Some(&more),
            );
            assert!(status.is_visible());
            assert!(!retry.is_visible());
            assert!(!more.is_visible());

            set_discovery_preview_state(
                DiscoveryPreviewState::Loading,
                &status,
                &retry,
                Some(&more),
            );
            assert_eq!(status.text(), tr("Loading apps…"));
            assert!(!retry.is_visible());
            assert!(!more.is_visible());

            set_discovery_preview_state(
                DiscoveryPreviewState::Loaded,
                &status,
                &retry,
                Some(&more),
            );
            assert!(!status.is_visible());
            assert!(!retry.is_visible());
            assert!(more.is_visible());
        });
    }

    #[test]
    fn categories_reuse_loaded_cards_but_more_fetches_the_next_page() {
        let fetch = || {
            Ok(store::CatalogPage {
                apps: vec![update_app("org.example.Editor")],
                has_next: true,
            })
        };
        category_page("test-category", 1, fetch).unwrap();
        let cached = category_page("test-category", 1, || panic!("duplicate download")).unwrap();
        assert!(cached.has_next);
        assert_eq!(cached.apps[0].id, "org.example.Editor");
        let next = category_page("test-category", 2, || {
            Ok(store::CatalogPage {
                apps: vec![update_app("org.example.Player")],
                has_next: false,
            })
        })
        .unwrap();
        assert_eq!(next.apps[0].id, "org.example.Player");
        assert!(!next.has_next);
    }

    #[test]
    fn each_store_tile_has_a_matching_loading_screen() {
        crate::with_gtk_test(|| {
            assert_eq!(CATEGORY_TILES.len(), 6);
            for &(key, title, icon, _) in CATEGORY_TILES {
                let screen = collection_loading_screen(key, tr(title));
                let badge = screen.first_child().and_downcast::<gtk::Image>().unwrap();
                assert_eq!(badge.icon_name().as_deref(), Some(icon));
                assert_eq!(
                    badge
                        .next_sibling()
                        .and_downcast::<gtk::Label>()
                        .unwrap()
                        .label(),
                    tr(title)
                );
                let line = screen.last_child().unwrap();
                assert!(line.first_child().unwrap().property::<bool>("spinning"));
                let stack = gtk::Stack::new();
                stack.add_named(&screen, Some("loading"));
                stack.add_named(&discovery_grid(), Some("apps"));
                for state in [
                    CollectionLoadState::LoadingFirstPage,
                    CollectionLoadState::Ready,
                    CollectionLoadState::LoadingNextPage,
                ] {
                    set_collection_load_state(
                        state,
                        &screen,
                        &gtk::Box::new(gtk::Orientation::Vertical, 0),
                        &gtk::Label::new(None),
                        &gtk::Button::new(),
                    );
                    let expected = if matches!(state, CollectionLoadState::LoadingFirstPage) {
                        "loading"
                    } else {
                        "apps"
                    };
                    assert_eq!(stack.visible_child_name().as_deref(), Some(expected));
                }
            }
        });
    }

    #[test]
    fn collection_load_screen_stays_visible_until_success() {
        crate::with_gtk_test(|| {
            let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let next_loading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let status = gtk::Label::new(None);
            let retry = gtk::Button::with_label("Try again");

            set_collection_load_state(
                CollectionLoadState::LoadingFirstPage,
                &loading,
                &next_loading,
                &status,
                &retry,
            );
            assert!(loading.is_visible());
            assert!(!status.is_visible());
            assert!(!retry.is_visible());

            set_collection_load_state(
                CollectionLoadState::LoadingFirstPage,
                &loading,
                &next_loading,
                &status,
                &retry,
            );
            assert!(loading.is_visible());
            assert!(!status.is_visible());
            assert!(!retry.is_visible());

            set_collection_load_state(
                CollectionLoadState::Ready,
                &loading,
                &next_loading,
                &status,
                &retry,
            );
            assert!(!loading.is_visible());
            assert!(!next_loading.is_visible());
            assert!(!status.is_visible());
            assert!(!retry.is_visible());
        });
    }

    #[test]
    fn collection_more_button_only_appears_when_more_results_exist() {
        crate::with_gtk_test(|| {
            let more = gtk::Button::with_label(tr("More"));

            set_collection_more_visible(true, &more);
            assert!(more.is_visible());

            set_collection_more_visible(false, &more);
            assert!(!more.is_visible());
        });
    }

    #[test]
    fn featured_banner_does_not_remove_a_card_from_a_full_grid() {
        assert!(!should_show_featured_banner(24));
        assert!(should_show_featured_banner(25));
    }

    #[test]
    fn category_failures_schedule_an_automatic_retry() {
        crate::with_gtk_test(|| {
            let button = gtk::Button::new();
            button.set_visible(false);
            let attempts = Rc::new(Cell::new(0));
            let attempts_for_click = attempts.clone();
            button.connect_clicked(move |_| attempts_for_click.set(attempts_for_click.get() + 1));

            let main_loop = glib::MainLoop::new(None, false);
            let loop_for_timeout = main_loop.clone();
            glib::timeout_add_local_once(Duration::from_millis(100), move || {
                loop_for_timeout.quit();
            });
            schedule_category_retry_after(&button, Duration::from_millis(1));
            main_loop.run();

            assert_eq!(attempts.get(), 1);
            assert!(!button.is_visible());
        });
    }

    #[test]
    fn outdated_store_search_results_are_discarded() {
        assert!(search_result_is_current(7, 7));
        assert!(!search_result_is_current(6, 7));
        assert_eq!(SEARCH_DEBOUNCE_MS, 200);
    }

    #[test]
    fn discovery_requests_are_bounded_to_avoid_flathub_bursts() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let threads = (0..12)
            .map(|_| {
                let (active, peak) = (active.clone(), peak.clone());
                DISCOVERY_POOL
                    .push(move || {
                        let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(count, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(10));
                        active.fetch_sub(1, Ordering::SeqCst);
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(peak.load(Ordering::SeqCst) <= MAX_DISCOVERY_REQUESTS);
        assert!(peak.load(Ordering::SeqCst) > 1);
    }
}

fn other_categories(window: &glib::WeakRef<adw::ApplicationWindow>) -> gtk::Box {
    use store::AddonCategory;

    let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
    section.append(&home_label(tr("Other categories"), "title-2"));
    let grid = discovery_grid();
    for (category, title, icon) in [
        (
            AddonCategory::Codecs,
            "Codecs",
            "multimedia-player-symbolic",
        ),
        (AddonCategory::Fonts, "Fonts", "font-x-generic-symbolic"),
        (
            AddonCategory::Drivers,
            "Hardware drivers",
            "video-display-symbolic",
        ),
        (
            AddonCategory::Input,
            "Input sources",
            "input-keyboard-symbolic",
        ),
        (
            AddonCategory::Languages,
            "Localization",
            "preferences-desktop-locale-symbolic",
        ),
    ] {
        let button = crate::navigation_button(tr(title), icon);
        button.add_css_class("packlift-store-card");
        button.set_hexpand(true);
        let owner = window.clone();
        button.connect_clicked(move |_| {
            if let Some(window) = owner.upgrade() {
                show_addons(&window, category, tr(title), icon);
            }
        });
        grid.append(&button);
    }
    section.append(&grid);
    section
}

fn show_addons(
    window: &adw::ApplicationWindow,
    category: store::AddonCategory,
    title: &str,
    icon: &'static str,
) {
    let (toolbar, header) = detail_page_toolbar(window, title, PageReturn::capture(window));
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(18);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    hero.add_css_class("packlift-store-detail-hero");
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(24);
    image.add_css_class("packlift-scope-icon");
    image.set_valign(gtk::Align::Center);
    hero.append(&image);
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    heading.append(&home_label(title, "title-2"));
    let introduction = home_label(
        tr("Flatpak add-ons from your configured repositories."),
        "dim-label",
    );
    introduction.set_max_width_chars(76);
    heading.append(&introduction);
    hero.append(&heading);
    body.append(&hero);
    let (loading, spinner) = addon_loading_indicator();
    body.append(&loading);
    let retry = gtk::Button::new();
    retry.set_visible(false);
    body.append(&retry);
    let status = home_label("", "dim-label");
    status.set_visible(false);
    status.set_max_width_chars(76);
    body.append(&status);
    let region = gtk::ListBox::new();
    region.set_selection_mode(gtk::SelectionMode::None);
    region.add_css_class("boxed-list");
    body.append(&region);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&adw::Clamp::builder().maximum_size(920).child(&body).build())
        .build();
    toolbar.set_content(Some(&scroll));
    crate::updates_ui::attach(&toolbar, &header, window);
    window.set_widget_name("packlift-store-addons");
    window.set_title(Some(title));
    window.set_content(Some(&toolbar));

    let (owner, status, region, loading, spinner) = (
        window.downgrade(),
        status.downgrade(),
        region.downgrade(),
        loading.downgrade(),
        spinner.downgrade(),
    );
    let load = Rc::new({
        let retry = retry.downgrade();
        move || {
            let (
                Some(status_widget),
                Some(region_widget),
                Some(loading_widget),
                Some(spinner_widget),
            ) = (
                status.upgrade(),
                region.upgrade(),
                loading.upgrade(),
                spinner.upgrade(),
            )
            else {
                return;
            };
            loading_widget.set_visible(true);
            spinner_widget.start();
            status_widget.set_visible(false);
            region_widget.remove_all();
            let retry = retry.clone();
            let (owner, status, region, loading, spinner) = (
                owner.clone(),
                status.clone(),
                region.clone(),
                loading.clone(),
                spinner.clone(),
            );
            background(
                move || worker().and_then(|runner| store::addons(&runner, category)),
                move |result| {
                    let (Some(status), Some(region), Some(loading), Some(spinner)) = (
                        status.upgrade(),
                        region.upgrade(),
                        loading.upgrade(),
                        spinner.upgrade(),
                    ) else {
                        return;
                    };
                    match result {
                        Ok((addons, partial)) => {
                            spinner.stop();
                            if partial {
                                status.set_text(tr(
                                    "Some repositories could not be reached; showing available add-ons.",
                                ));
                                status.set_visible(true);
                            } else if addons.is_empty() {
                                status.set_text(tr("No Flatpak add-ons found in this category."));
                                status.set_visible(true);
                            } else {
                                status.set_text(tr("Preparing the add-on list…"));
                                status.set_visible(true);
                            }
                            if addons.is_empty() {
                                loading.set_visible(false);
                                return;
                            }
                            let mut grouped = std::collections::BTreeMap::new();
                            for addon in addons {
                                grouped
                                    .entry((
                                        addon.name.clone(),
                                        addon.reference.clone(),
                                        addon.remote.name.clone(),
                                        addon.remote.url.clone(),
                                    ))
                                    .or_insert_with(Vec::new)
                                    .push(addon);
                            }
                            let mut addons = grouped.into_values();
                            let owner = owner.clone();
                            let status = status.downgrade();
                            let region = region.downgrade();
                            let loading = loading.downgrade();
                            glib::idle_add_local(move || {
                                let (Some(status), Some(region), Some(loading)) =
                                    (status.upgrade(), region.upgrade(), loading.upgrade())
                                else {
                                    return glib::ControlFlow::Break;
                                };
                                for _ in 0..16 {
                                    let Some(addon_group) = addons.next() else {
                                        loading.set_visible(false);
                                        status.set_visible(partial);
                                        if partial {
                                            status.set_text(tr(
                                                "Some repositories could not be reached; showing available add-ons.",
                                            ));
                                        }
                                        return glib::ControlFlow::Break;
                                    };
                                    region.append(&addon_row(&owner, icon, addon_group));
                                }
                                glib::ControlFlow::Continue
                            });
                        }
                        Err(error) => {
                            status.set_tooltip_text(Some(&error.to_string()));
                            loading.set_visible(true);
                            spinner.start();
                            if let Some(retry) = retry.upgrade() {
                                schedule_category_retry(&retry);
                            }
                        }
                    }
                },
            );
        }
    });
    let load_on_retry = load.clone();
    retry.connect_clicked(move |_| load_on_retry());
    load();
}

fn addon_loading_indicator() -> (gtk::Box, gtk::Spinner) {
    let loading = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    loading.add_css_class("packlift-addon-loading");
    loading.set_margin_top(8);
    loading.set_margin_bottom(8);
    loading.set_hexpand(true);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(24, 24);
    spinner.set_valign(gtk::Align::Center);
    spinner.start();
    loading.append(&spinner);
    let message = home_label(
        tr("Checking configured repositories. This may take a little while."),
        "dim-label",
    );
    message.set_max_width_chars(68);
    message.set_hexpand(true);
    message.set_wrap(true);
    message.set_valign(gtk::Align::Center);
    loading.append(&message);
    (loading, spinner)
}

fn addon_row(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    icon: &str,
    mut choices: Vec<store::Addon>,
) -> gtk::ListBoxRow {
    choices.sort_by_key(|addon| addon.remote.destination == Destination::System);
    let first = &choices[0];
    let scope_summary = choices
        .iter()
        .map(|addon| {
            let scope = match addon.remote.destination {
                Destination::User => tr("Account"),
                Destination::System => tr("System"),
            };
            let state = if addon.installed {
                tr("Installed")
            } else {
                tr("Available")
            };
            format!("{scope}: {state}")
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let row = gtk::ListBoxRow::builder()
        .activatable(false)
        .selectable(false)
        .focusable(false)
        .tooltip_text(format!("{scope_summary}\n{}", first.reference))
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.add_css_class("packlift-addon-row");
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(18);
    image.add_css_class("packlift-scope-icon");
    image.set_valign(gtk::Align::Center);
    content.append(&image);

    let labels = gtk::Box::new(gtk::Orientation::Vertical, 3);
    labels.set_hexpand(true);
    labels.set_valign(gtk::Align::Center);
    labels.append(&addon_label(&first.name, "heading"));
    if !first.description.is_empty() {
        labels.append(&addon_label(&first.description, "dim-label"));
    }
    let mut reference = first.reference.split('/');
    let _ = reference.next(); // Flatpak reference kind, always "runtime" here.
    let id = reference.next().unwrap_or(&first.reference);
    let arch = reference.next().unwrap_or_default();
    let branch = reference.next().unwrap_or_default();
    labels.append(&addon_label(id, "packlift-addon-metadata"));
    let context = format!("{} · {branch} · {arch}", first.remote.label());
    let repository = addon_label(&context, "packlift-addon-metadata");
    repository.set_tooltip_text(Some(&format!("{context}\n{scope_summary}")));
    labels.append(&repository);
    content.append(&labels);

    let pending: Vec<_> = choices
        .into_iter()
        .filter(|addon| !addon.installed)
        .collect();
    if pending.is_empty() {
        let installed = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        installed.add_css_class("packlift-addon-installed");
        installed.set_valign(gtk::Align::Center);
        installed.append(&gtk::Image::from_icon_name("emblem-ok-symbolic"));
        installed.append(&gtk::Label::new(Some(tr("Installed"))));
        content.append(&installed);
    } else if let [addon] = pending.as_slice() {
        let install = addon_install_button(tr("Install"));
        install.set_tooltip_text(Some(match addon.remote.destination {
            Destination::User => tr("Install for my account"),
            Destination::System => tr("Install for the system"),
        }));
        queue_addon_install(window, &install, addon.clone());
        content.append(&install);
    } else {
        let install = gtk::MenuButton::builder()
            .label(tr("Install"))
            .valign(gtk::Align::Center)
            .width_request(100)
            .build();
        let popover = gtk::Popover::new();
        let options = gtk::Box::new(gtk::Orientation::Vertical, 6);
        options.set_margin_top(8);
        options.set_margin_bottom(8);
        options.set_margin_start(8);
        options.set_margin_end(8);
        for addon in pending {
            let label = match addon.remote.destination {
                Destination::User => tr("Install for my account"),
                Destination::System => tr("Install for the system"),
            };
            let action = addon_install_button(label);
            action.set_halign(gtk::Align::Fill);
            queue_addon_install(window, &action, addon);
            options.append(&action);
        }
        popover.set_child(Some(&options));
        install.set_popover(Some(&popover));
        content.append(&install);
    }
    row.set_child(Some(&content));
    row
}

fn addon_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .tooltip_text(text)
        .build();
    label.add_css_class(class);
    label
}

fn addon_install_button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .width_request(100)
        .build()
}

fn queue_addon_install(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    button: &gtk::Button,
    addon: store::Addon,
) {
    let owner = window.clone();
    let title = format!(
        "{} · {} · {} · {}",
        tr("Installing Flatpak add-on"),
        addon.name,
        addon.reference,
        match addon.remote.destination {
            Destination::User => tr("Account"),
            Destination::System => tr("System"),
        }
    );
    button.connect_clicked(move |button| {
        let Some(app) = owner.upgrade().and_then(|window| window.application()) else {
            return;
        };
        if crate::operations_ui::has_active_title(&title) {
            return;
        }
        let original_label = button.label().unwrap_or_default();
        button.set_sensitive(false);
        button.set_label(tr("Queued"));
        let (completed, released) = (button.downgrade(), button.downgrade());
        let addon = addon.clone();
        crate::operations_ui::submit(
            &app,
            &title,
            move |log| store::install_addon(&Runner::new(None, log)?, &addon).map(|_| None),
            move |result| {
                if result.is_ok() {
                    if let Some(button) = completed.upgrade() {
                        button.set_label(tr("Installed"));
                    }
                }
            },
            move || {
                if let Some(button) = released
                    .upgrade()
                    .filter(|button| button.label().as_deref() == Some(tr("Queued")))
                {
                    button.set_label(&original_label);
                    button.set_sensitive(true);
                }
            },
        );
    });
}

#[cfg(test)]
mod addon_tests {
    use super::*;

    #[test]
    fn addon_loading_indicator_is_a_compact_full_width_row() {
        crate::with_gtk_test(|| {
            let (loading, spinner) = addon_loading_indicator();

            assert_eq!(loading.orientation(), gtk::Orientation::Horizontal);
            assert_eq!(loading.height_request(), -1);
            assert!(!loading.vexpands());
            assert_eq!(
                loading.first_child().unwrap(),
                spinner.upcast::<gtk::Widget>()
            );
            assert!(loading.has_css_class("packlift-addon-loading"));
        });
    }

    #[test]
    fn addon_rows_keep_actions_on_one_line_and_identify_runtime_variants() {
        crate::with_gtk_test(|| {
            let addon = store::Addon {
                remote: store::flathub_remote(Destination::User),
                reference: "runtime/org.freedesktop.Platform.codecs-extra/x86_64/25.08-extra"
                    .into(),
                name: "Codecs Extra Extension".into(),
                description: "This extension contains extra codecs for the Flatpak platform."
                    .into(),
                installed: true,
            };
            let mut system = addon.clone();
            system.remote.destination = Destination::System;
            let window = glib::WeakRef::new();
            let icon = "multimedia-player-symbolic";

            let installed_row = addon_row(&window, icon, vec![addon.clone(), system.clone()]);
            let content = installed_row.child().and_downcast::<gtk::Box>().unwrap();
            let badge = content.last_child().and_downcast::<gtk::Box>().unwrap();
            assert!(badge.has_css_class("packlift-addon-installed"));
            let label = badge.last_child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(label.text(), tr("Installed"));
            assert!(!label.wraps());
            let labels = badge.prev_sibling().and_downcast::<gtk::Box>().unwrap();
            let metadata = labels.last_child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(metadata.text(), "Flathub · 25.08-extra · x86_64");
            let id = metadata
                .prev_sibling()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(id.text(), "org.freedesktop.Platform.codecs-extra");
            assert_eq!(id.ellipsize(), gtk::pango::EllipsizeMode::End);
            assert!(id.is_single_line_mode());
            assert!(installed_row.measure(gtk::Orientation::Horizontal, -1).0 <= 320);

            system.installed = false;
            let install_row = addon_row(&window, icon, vec![addon.clone(), system.clone()]);
            let content = install_row.child().and_downcast::<gtk::Box>().unwrap();
            let button = content.last_child().and_downcast::<gtk::Button>().unwrap();
            let label = button.child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(label.text(), tr("Install"));
            assert!(!label.wraps());
            assert_eq!(
                button.tooltip_text().as_deref(),
                Some(tr("Install for the system"))
            );
            assert!(install_row.measure(gtk::Orientation::Horizontal, -1).0 <= 320);

            let mut user = addon;
            user.installed = false;
            let menu_row = addon_row(&window, icon, vec![user, system]);
            let content = menu_row.child().and_downcast::<gtk::Box>().unwrap();
            let menu = content
                .last_child()
                .and_downcast::<gtk::MenuButton>()
                .unwrap();
            assert_eq!(menu.label().as_deref(), Some(tr("Install")));
            let options = menu
                .popover()
                .unwrap()
                .child()
                .and_downcast::<gtk::Box>()
                .unwrap();
            let mut action = options.first_child();
            for expected in [tr("Install for my account"), tr("Install for the system")] {
                let button = action.and_downcast::<gtk::Button>().unwrap();
                let label = button.child().and_downcast::<gtk::Label>().unwrap();
                assert_eq!(label.text(), expected);
                assert!(!label.wraps());
                action = button.next_sibling();
            }
            assert!(action.is_none());
            assert!(menu_row.measure(gtk::Orientation::Horizontal, -1).0 <= 320);
        });
    }
}

fn show_collection(
    window: &adw::ApplicationWindow,
    remote: &Remote,
    collection: &'static str,
    title: &'static str,
) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    back_to_previous(&toolbar, &header, window);
    toolbar.add_top_bar(&header);

    let section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    section.set_margin_top(18);
    section.set_margin_bottom(18);
    section.set_margin_start(18);
    section.set_margin_end(18);
    section.set_vexpand(true);
    let loading = collection_loading_screen(collection, title);
    let tiles = discovery_grid();
    let pages = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(180)
        .vhomogeneous(false)
        .vexpand(true)
        .build();
    pages.add_named(&loading, Some("loading"));
    pages.add_named(&tiles, Some("apps"));
    tiles.set_valign(gtk::Align::Start);
    section.append(&pages);
    let next_loading = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    next_loading.set_halign(gtk::Align::Center);
    let next_spinner = gtk::Spinner::new();
    next_spinner.set_size_request(20, 20);
    next_spinner.start();
    next_loading.append(&next_spinner);
    next_loading.append(&home_label(tr("Loading more apps…"), "dim-label"));
    next_loading.set_visible(false);
    section.append(&next_loading);
    let more = text_button(tr("More"));
    more.set_halign(gtk::Align::Center);
    more.set_visible(false);
    section.append(&more);
    let status = home_label("", "dim-label");
    status.set_visible(false);
    section.append(&status);
    let retry = text_button(tr("Try again"));
    retry.set_halign(gtk::Align::Start);
    retry.set_visible(false);
    section.append(&retry);
    let clamp = adw::Clamp::builder()
        .maximum_size(1180)
        .child(&section)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&clamp)
        .build();
    toolbar.set_content(Some(&scroll));
    crate::updates_ui::attach(&toolbar, &header, window);

    let page = Rc::new(Cell::new(1usize));
    let has_next = Rc::new(Cell::new(true));
    let busy = Rc::new(Cell::new(false));
    let failed_page = Rc::new(Cell::new(None));
    let retry_delay = Rc::new(Cell::new(4_u64));
    let load = Rc::new({
        let (tiles, status, retry, loading, next_loading, more) = (
            tiles.downgrade(),
            status.downgrade(),
            retry.downgrade(),
            loading.downgrade(),
            next_loading.downgrade(),
            more.downgrade(),
        );
        let window = window.downgrade();
        let remote = remote.clone();
        let page = page.clone();
        let has_next = has_next.clone();
        let busy = busy.clone();
        let failed_page = failed_page.clone();
        move |number: usize| {
            if busy.get() {
                return;
            }
            if number > 1 && !has_next.get() {
                return;
            }
            let (
                Some(tiles),
                Some(status),
                Some(retry),
                Some(loading),
                Some(next_loading),
                Some(more),
            ) = (
                tiles.upgrade(),
                status.upgrade(),
                retry.upgrade(),
                loading.upgrade(),
                next_loading.upgrade(),
                more.upgrade(),
            )
            else {
                return;
            };
            busy.set(true);
            failed_page.set(None);
            more.set_visible(false);
            set_collection_load_state(
                if number == 1 {
                    CollectionLoadState::LoadingFirstPage
                } else {
                    CollectionLoadState::LoadingNextPage
                },
                &loading,
                &next_loading,
                &status,
                &retry,
            );
            let retry_delay = retry_delay.clone();
            let failed_page = failed_page.clone();
            let (window, remote, page, has_next, busy) = (
                window.clone(),
                remote.clone(),
                page.clone(),
                has_next.clone(),
                busy.clone(),
            );
            background(
                move || {
                    category_page(collection, number, || {
                        store::discovery_page(&worker()?, collection, number)
                    })
                },
                move |result| {
                    busy.set(false);
                    match result {
                        Ok(result) => {
                            retry_delay.set(4);
                            page.set(number);
                            has_next.set(result.has_next);
                            let show_more = result.has_next;
                            if number == 1 {
                                tiles.remove_all();
                            }
                            for (position, app) in result.apps.into_iter().enumerate() {
                                let color = (number + position * 5) % APP_COLORS.len();
                                tiles.append(&app_card(&window, remote.clone(), app, color));
                            }
                            set_collection_load_state(
                                if tiles.first_child().is_none() {
                                    CollectionLoadState::Empty
                                } else {
                                    CollectionLoadState::Ready
                                },
                                &loading,
                                &next_loading,
                                &status,
                                &retry,
                            );
                            set_collection_more_visible(show_more, &more);
                        }
                        Err(error) => {
                            set_collection_load_state(
                                if number == 1 {
                                    CollectionLoadState::LoadingFirstPage
                                } else {
                                    CollectionLoadState::LoadingNextPage
                                },
                                &loading,
                                &next_loading,
                                &status,
                                &retry,
                            );
                            status.set_tooltip_text(Some(&error.to_string()));
                            failed_page.set(Some(number));
                            status.set_text(tr("Could not load apps in this category."));
                            status.set_visible(true);
                            retry.set_visible(true);
                            let delay = retry_delay.get();
                            retry_delay.set((delay * 2).min(120));
                            schedule_category_retry_after(&retry, Duration::from_secs(delay));
                        }
                    }
                },
            );
        }
    });

    let retry_load = load.clone();
    let retry_page = failed_page.clone();
    retry.connect_clicked(move |_| {
        if let Some(number) = retry_page.get() {
            retry_load(number);
        }
    });
    let load_more = load.clone();
    let page_for_button = page.clone();
    more.connect_clicked(move |_| {
        load_more(page_for_button.get() + 1);
    });
    window.set_widget_name("packlift-store-collection");
    window.set_title(Some(title));
    window.set_content(Some(&toolbar));
    load(1);
}

#[derive(Clone, Copy)]
enum CollectionLoadState {
    LoadingFirstPage,
    LoadingNextPage,
    Ready,
    Empty,
}

fn set_collection_load_state(
    state: CollectionLoadState,
    loading: &gtk::Box,
    next_loading: &gtk::Box,
    status: &gtk::Label,
    retry: &gtk::Button,
) {
    let first = matches!(state, CollectionLoadState::LoadingFirstPage);
    if let Some(stack) = loading.parent().and_downcast::<gtk::Stack>() {
        stack.set_visible_child_name(if first { "loading" } else { "apps" });
        stack.set_vexpand(first);
    } else {
        loading.set_visible(first);
    }
    next_loading.set_visible(matches!(state, CollectionLoadState::LoadingNextPage));
    status.set_visible(matches!(state, CollectionLoadState::Empty));
    retry.set_visible(false);
    if matches!(state, CollectionLoadState::Empty) {
        status.set_text(tr("No apps match this search."));
    }
}

fn set_collection_more_visible(has_more: bool, more: &gtk::Button) {
    more.set_visible(has_more);
}

fn schedule_category_retry(button: &gtk::Button) {
    schedule_category_retry_after(button, Duration::from_secs(8));
}

fn schedule_category_retry_after(button: &gtk::Button, delay: Duration) {
    let button = button.downgrade();
    glib::timeout_add_local_once(delay, move || {
        if let Some(button) = button.upgrade() {
            button.emit_clicked();
        }
    });
}

fn load_daily_feature(
    section: &gtk::Box,
    window: &glib::WeakRef<adw::ApplicationWindow>,
    remote: &Remote,
) {
    let (window, remote) = (window.clone(), remote.clone());
    let fetch_remote = remote.clone();
    load_discovery_preview(
        section,
        section,
        move || {
            let runner = worker()?;
            let mut apps = store::discovery_page(&runner, "trending", 1)?.apps;
            if apps.is_empty() {
                return Ok(None);
            }
            let days = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                / 86400;
            let index = days as usize % apps.len();
            let app = apps.swap_remove(index);
            let preview = store::app_details(&runner, &fetch_remote, &app)
                .ok()
                .and_then(|details| {
                    let shot = details.screenshots.into_iter().next()?;
                    let bytes = store::screenshot_bytes(&runner, &shot.url).ok()?;
                    Some((bytes, shot.caption))
                });
            Ok(Some((app, preview)))
        },
        move |result| {
            let (app, preview) = result?;
            let color = app_color(&app.id);
            if let Some((bytes, caption)) = preview {
                let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
                if let Ok(pixbuf) = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
                    &stream,
                    1440,
                    1440,
                    true,
                    gio::Cancellable::NONE,
                ) {
                    let featured = FeaturedApp {
                        remote: remote.clone(),
                        app,
                        image: gtk::gdk::Texture::for_pixbuf(&pixbuf),
                        caption,
                    };
                    return Some(featured_app(&window, &featured, color).upcast());
                }
            }
            Some(app_card(&window, remote.clone(), app, color).upcast())
        },
        None,
    );
}

fn store_carousel() -> (gtk::Box, adw::Carousel) {
    let feature = gtk::Box::new(gtk::Orientation::Vertical, 4);
    feature.set_visible(false);
    let carousel = adw::Carousel::builder()
        .allow_scroll_wheel(false)
        .reveal_duration(0)
        .hexpand(true)
        .build();
    feature.append(&carousel);

    let wheel = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE,
    );
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    let slides = carousel.downgrade();
    wheel.connect_scroll(move |_, dx, dy| {
        let Some(carousel) = slides.upgrade().filter(|carousel| carousel.n_pages() > 1) else {
            return glib::Propagation::Proceed;
        };
        let delta = if dy.abs() >= dx.abs() { dy } else { dx };
        if delta == 0.0 {
            return glib::Propagation::Proceed;
        }
        advance_banner(&carousel, if delta > 0.0 { 1 } else { -1 });
        glib::Propagation::Stop
    });
    carousel.add_controller(wheel);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    controls.set_halign(gtk::Align::Center);
    controls.set_visible(false);
    let indicator = adw::CarouselIndicatorDots::builder()
        .carousel(&carousel)
        .build();
    for (step, icon, label) in [
        (-1, "go-previous-symbolic", tr("Previous")),
        (1, "go-next-symbolic", tr("Next")),
    ] {
        if step == 1 {
            controls.append(&indicator);
        }
        let button = gtk::Button::from_icon_name(icon);
        button.add_css_class("flat");
        button.set_tooltip_text(Some(label));
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        let slides = carousel.downgrade();
        button.connect_clicked(move |_| {
            if let Some(carousel) = slides.upgrade() {
                advance_banner(&carousel, step);
            }
        });
        controls.append(&button);
    }
    let nav = controls.downgrade();
    carousel.connect_n_pages_notify(move |carousel| {
        if let Some(nav) = nav.upgrade() {
            nav.set_visible(carousel.n_pages() > 1);
        }
    });
    feature.append(&controls);

    let pointer = gtk::EventControllerMotion::new();
    feature.add_controller(pointer.clone());
    let focus = gtk::EventControllerFocus::new();
    feature.add_controller(focus.clone());
    let interval = std::time::Duration::from_secs(6);
    let next_rotation = Cell::new(std::time::Instant::now() + interval);
    let slides = carousel.downgrade();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        let Some(carousel) = slides.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let now = std::time::Instant::now();
        if !carousel.is_mapped() || pointer.contains_pointer() || focus.contains_focus() {
            next_rotation.set(now + interval);
        } else if now >= next_rotation.get() {
            advance_banner(&carousel, 1);
            next_rotation.set(now + interval);
        }
        glib::ControlFlow::Continue
    });
    (feature, carousel)
}

fn advance_banner(carousel: &adw::Carousel, step: i64) {
    let count = i64::from(carousel.n_pages());
    if count > 1 {
        let current = carousel.position().round() as i64;
        let next = (current + step).rem_euclid(count) as u32;
        carousel.scroll_to(&carousel.nth_page(next), true);
    }
}

fn show_app(window: &adw::ApplicationWindow, remote: &Remote, app: &CatalogApp, color: usize) {
    let previous_page = PageReturn::capture(window);
    let key = format!(
        "{}:{}:{}",
        remote.destination.flag(),
        remote.url,
        app.reference
    );
    if let Some((details, facts)) = DETAIL_CACHE.with_borrow(|cache| {
        cache
            .iter()
            .find(|(id, time, _, _)| id == &key && time.elapsed() < Duration::from_secs(300))
            .map(|(_, _, details, facts)| (details.clone(), facts.clone()))
    }) {
        show_app_details(
            window,
            remote,
            app,
            color,
            Ok(details),
            facts,
            previous_page,
        );
        return;
    }
    window.set_widget_name("packlift-store-loading");
    let (toolbar, header) = detail_page_toolbar(window, &app.name, previous_page.clone());
    let previous = previous_page;
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_halign(gtk::Align::Center);
    body.set_valign(gtk::Align::Center);
    body.set_hexpand(true);
    body.set_vexpand(true);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(36, 36);
    spinner.start();
    spinner.set_halign(gtk::Align::Center);
    body.append(&spinner);
    let title = home_label(&app.name, "title-3");
    title.set_halign(gtk::Align::Center);
    body.append(&title);
    let status = home_label(tr("Loading app information…"), "dim-label");
    status.set_halign(gtk::Align::Center);
    body.append(&status);
    toolbar.set_content(Some(&body));
    crate::updates_ui::attach(&toolbar, &header, window);
    window.set_title(Some(&app.name));
    window.set_content(Some(&toolbar));
    window.present();

    let loading = toolbar.upcast::<gtk::Widget>().downgrade();
    let window = window.downgrade();
    let remote = remote.clone();
    let app = app.clone();
    let (detail_remote, detail_app) = (remote.clone(), app.clone());
    background(
        move || match worker() {
            Ok(runner) => std::thread::scope(|tasks| {
                let facts = detail_remote
                    .flathub
                    .then(|| tasks.spawn(|| store::flathub_facts(&runner, &detail_app)));
                let details = store::app_details(&runner, &detail_remote, &detail_app);
                (
                    details,
                    facts.and_then(|task| task.join().ok()).unwrap_or_default(),
                )
            }),
            Err(error) => (Err(error), store::FlathubFacts::default()),
        },
        move |(details, facts)| {
            if let Ok(details) = &details {
                DETAIL_CACHE.with_borrow_mut(|cache| {
                    cache.retain(|(id, _, _, _)| *id != key);
                    if cache.len() >= 48 {
                        cache.pop_front();
                    }
                    cache.push_back((key, Instant::now(), details.clone(), facts.clone()));
                });
            }
            let (Some(window), Some(loading)) = (window.upgrade(), loading.upgrade()) else {
                return;
            };
            if window.content().as_ref() == Some(&loading) {
                show_app_details(&window, &remote, &app, color, details, facts, previous);
            }
        },
    );
}

fn detail_page_toolbar(
    window: &adw::ApplicationWindow,
    title: &str,
    previous: Option<PageReturn>,
) -> (adw::ToolbarView, adw::HeaderBar) {
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    if let Some(previous) = previous {
        let owner = window.downgrade();
        page_navigation(
            &toolbar,
            &header,
            tr("Back"),
            "go-previous-symbolic",
            move || {
                if let Some(window) = owner.upgrade() {
                    previous.restore(&window);
                }
            },
        );
    }
    toolbar.add_top_bar(&header);
    (toolbar, header)
}

fn store_detail_progress_slot(hero: &gtk::Box) -> gtk::Box {
    let progress = gtk::Box::new(gtk::Orientation::Vertical, 0);
    progress.set_visible(false);
    progress.set_hexpand(true);
    hero.append(&progress);
    progress
}

fn show_app_details(
    window: &adw::ApplicationWindow,
    remote: &Remote,
    app: &CatalogApp,
    color: usize,
    details_result: std::result::Result<store::AppDetails, packlift::core::PackliftError>,
    extra: store::FlathubFacts,
    previous: Option<PageReturn>,
) {
    window.set_widget_name("packlift-store-details");
    let body = gtk::Box::new(gtk::Orientation::Vertical, 24);
    body.set_margin_start(20);
    body.set_margin_end(20);
    body.set_margin_top(18);
    body.set_margin_bottom(24);

    let hero = gtk::Box::new(gtk::Orientation::Vertical, 16);
    hero.add_css_class("packlift-store-detail-hero");
    let identity = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    identity.append(&catalog_icon_frame(app, 76, 88));
    let title = gtk::Box::new(gtk::Orientation::Vertical, 4);
    title.set_hexpand(true);
    title.set_valign(gtk::Align::Center);
    title.append(&home_label(&app.name, "title-1"));
    if !app.summary.is_empty() && app.summary != app.id {
        title.append(&home_label(&app.summary, "dim-label"));
    }
    let developer = home_label("", "dim-label");
    developer.set_size_request(-1, 20);
    title.append(&developer);
    identity.append(&title);
    let install_controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    install_controls.set_valign(gtk::Align::Center);
    let repository = gtk::DropDown::new(
        Some(gtk::StringList::new(&[&remote.label()])),
        None::<gtk::Expression>,
    );
    repository.set_tooltip_text(Some(tr("Repository")));
    repository.update_property(&[gtk::accessible::Property::Label(tr("Repository"))]);
    repository.set_sensitive(false);
    install_controls.append(&repository);
    let install = gtk::MenuButton::builder()
        .label(tr("Install"))
        .direction(gtk::ArrowType::Down)
        .sensitive(false)
        .build();
    install.add_css_class("suggested-action");
    install.add_css_class("pill");
    install.set_width_request(104);
    install_controls.append(&install);
    if remote.flathub {
        install_controls.append(&favorite_button(app, window));
    }
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 6);
    actions.set_hexpand(false);
    actions.set_valign(gtk::Align::Center);
    actions.append(&install_controls);
    identity.append(&actions);

    let installed_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    installed_actions.set_visible(false);
    let open = text_button(tr("Open"));
    open.add_css_class("suggested-action");
    open.add_css_class("pill");
    installed_actions.append(&open);

    let uninstall = gtk::MenuButton::builder()
        .label(tr("Uninstall"))
        .direction(gtk::ArrowType::Down)
        .build();
    uninstall.set_valign(gtk::Align::Center);
    uninstall.add_css_class("destructive-action");
    uninstall.add_css_class("pill");
    installed_actions.append(&uninstall);
    actions.append(&installed_actions);
    hero.append(&identity);
    let progress = store_detail_progress_slot(&hero);

    let facts = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(1)
        .max_children_per_line(4)
        .homogeneous(true)
        .column_spacing(1)
        .row_spacing(1)
        .build();
    facts.set_vexpand(false);
    facts.set_visible(false);
    facts.add_css_class("packlift-store-facts");
    facts.set_overflow(gtk::Overflow::Hidden);
    body.append(&hero);

    let gallery = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let gallery_status = home_label(tr("Loading screenshots…"), "dim-label");
    gallery_status.set_valign(gtk::Align::Center);
    gallery.append(&gallery_status);
    body.append(&gallery);

    let about = gtk::Box::new(gtk::Orientation::Vertical, 8);
    about.append(&home_label(tr("About this app"), "title-3"));
    let description = home_label("", "");
    description.set_selectable(true);
    description.set_visible(false);
    about.append(&description);
    let app_id = home_label(&app.id, "dim-label");
    app_id.set_selectable(true);
    about.append(&app_id);
    body.append(&about);
    body.append(&facts);

    let releases = gtk::Box::new(gtk::Orientation::Vertical, 12);
    releases.set_visible(false);
    body.append(&releases);
    let (sources_section, sources) = detail_list(tr("Sources"));
    body.append(&sources_section);
    let project = gtk::Box::new(gtk::Orientation::Vertical, 12);
    project.set_visible(false);
    body.append(&project);
    let reviews = gtk::Box::new(gtk::Orientation::Vertical, 10);
    reviews.set_visible(remote.flathub);
    body.append(&reviews);
    let similar_section = gtk::Box::new(gtk::Orientation::Vertical, 8);
    similar_section.set_visible(false);
    similar_section.append(&home_label(tr("Suggested apps"), "title-3"));
    let similar = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(1)
        .max_children_per_line(3)
        .homogeneous(true)
        .row_spacing(8)
        .column_spacing(8)
        .build();
    similar_section.append(&similar);
    body.append(&similar_section);

    let layout = adw::Clamp::builder()
        .maximum_size(900)
        .tightening_threshold(790)
        .child(&body)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .hexpand(true)
        .child(&layout)
        .build();
    let (toolbar, header) = detail_page_toolbar(window, &app.name, previous);
    toolbar.set_content(Some(&scroll));
    crate::updates_ui::attach(&toolbar, &header, window);
    window.set_widget_name("packlift-store-details");
    window.set_title(Some(&app.name));
    let installed = Rc::new(RefCell::new(Vec::new()));
    let launch_state = installed.clone();
    let application = window.application().map(|app| app.downgrade());
    open.connect_clicked(move |_| {
        let records = launch_state.borrow();
        let record = records
            .iter()
            .find(|record: &&Value| record["flatpak_scope"] == "user")
            .or_else(|| records.first());
        if let (Some(record), Some(app)) = (
            record,
            application.as_ref().and_then(glib::WeakRef::upgrade),
        ) {
            if let (Some(scope), Some(target)) =
                (record["flatpak_scope"].as_str(), record["target"].as_str())
            {
                app.activate_action(
                    "open-installed-flatpak",
                    Some(&(scope, target).to_variant()),
                );
            }
        }
    });
    let remove = uninstall.downgrade();
    let owner = window.downgrade();
    let job = progress.downgrade();
    let name = app.name.clone();
    let installed_state = installed.clone();
    let controls = install_controls.downgrade();
    let refresh_button = installed_actions.downgrade();
    let open_button = open.downgrade();
    let app_id = app.id.clone();
    let refresh_installation = move || {
        let id = app_id.clone();
        let open_button = open_button.clone();
        let (remove, owner, job, name) = (remove.clone(), owner.clone(), job.clone(), name.clone());
        let state = installed_state.clone();
        let (controls, refresh_button) = (controls.clone(), refresh_button.clone());
        let (Some(install_controls), Some(button)) = (controls.upgrade(), refresh_button.upgrade())
        else {
            return;
        };
        install_controls.set_sensitive(false);
        button.set_sensitive(false);
        background(
            move || crate::installer()?.flatpak_app_installations(&id),
            move |result| {
                let (Some(controls), Some(button)) = (controls.upgrade(), refresh_button.upgrade())
                else {
                    return;
                };
                if let Ok(records) = result {
                    let is_installed = !records.is_empty();
                    if let Some(remove) = remove.upgrade() {
                        remove.set_popover(
                            is_installed
                                .then(|| {
                                    uninstall_scope_popover(&owner, &job, &name, records.clone())
                                })
                                .as_ref(),
                        );
                    }
                    *state.borrow_mut() = records;
                    controls.set_visible(!is_installed);
                    button.set_visible(is_installed);
                }
                controls.set_sensitive(true);
                button.set_sensitive(true);
                if button.is_visible() && button.root().is_some_and(|root| root.focus().is_none()) {
                    if let Some(open) = open_button.upgrade() {
                        open.grab_focus();
                    }
                }
            },
        );
    };
    let on_map = refresh_installation.clone();
    let job = progress.downgrade();
    toolbar.connect_map(move |_| {
        if job.upgrade().is_some_and(|job| !job.is_visible()) {
            on_map();
        }
    });
    let (controls, installed_group, install_button) = (
        install_controls.downgrade(),
        installed_actions.downgrade(),
        install.downgrade(),
    );
    progress.connect_visible_notify(move |progress| {
        if let Some(install) = install_button.upgrade() {
            install.set_visible(!progress.is_visible());
        }
        if progress.is_visible() {
            if let (Some(controls), Some(installed)) =
                (controls.upgrade(), installed_group.upgrade())
            {
                controls.set_sensitive(false);
                installed.set_visible(false);
            }
        } else {
            refresh_installation();
        }
    });
    let preferred = remote.clone();
    let parent = window.downgrade();
    let job = progress.downgrade();
    let install_app = move |source: Remote, app: CatalogApp| {
        if let (Some(window), Some(progress)) = (parent.upgrade(), job.upgrade()) {
            install_store_app(&window, &progress, source, app);
        }
    };
    let (repository, install) = (repository.downgrade(), install.downgrade());
    load_detail_sources(remote, app, sources_section, sources, move |choices| {
        if let (Some(repository), Some(install)) = (repository.upgrade(), install.upgrade()) {
            bind_install_menu(&repository, &install, &preferred, choices, install_app);
        }
    });
    if let Some(size) = extra.download_size {
        facts.append(&store_fact(
            "folder-download-symbolic",
            tr("Download size"),
            &glib::format_size(size),
            tr("Additional runtimes may need to be downloaded."),
        ));
    }
    if let Some(groups) = extra.permissions {
        facts.append(&permissions_fact(groups));
    }
    let catalog_source = remote.clone();
    let id = app.id.clone();
    let parent = window.downgrade();
    let category = details_result
        .as_ref()
        .ok()
        .and_then(|details| details.category.clone());
    let (parent_for_cards, id) = (parent.clone(), id);
    background(
        move || {
            worker()
                .map(|runner| {
                    store::suggested_apps(&runner, &catalog_source, &id, category.as_deref())
                })
                .unwrap_or_default()
        },
        move |apps| {
            similar_section.set_visible(!apps.is_empty());
            for (index, (remote, app)) in apps.into_iter().enumerate() {
                similar.append(&app_card(
                    &parent_for_cards,
                    remote,
                    app,
                    (color + index + 1) % APP_COLORS.len(),
                ));
            }
        },
    );
    let review_version = details_result
        .as_ref()
        .ok()
        .and_then(|details| details.releases.first())
        .map_or("unknown", |release| release.version.as_str())
        .to_owned();
    match details_result {
        Ok(details) => {
            developer.set_text(&details.developer);
            developer.set_visible(!details.developer.is_empty());
            if let Some(adaptive) = details.adaptive {
                facts.append(&store_fact(
                    if adaptive {
                        "phone-symbolic"
                    } else {
                        "computer-symbolic"
                    },
                    tr("Device support"),
                    if adaptive {
                        tr("Adaptive")
                    } else {
                        tr("Desktop")
                    },
                    if adaptive {
                        tr("Works on phones, tablets and desktops.")
                    } else {
                        tr("Designed primarily for desktops.")
                    },
                ));
                facts.set_visible(true);
            }
            if let Some(age) = details.age {
                facts.append(&store_fact(
                    "avatar-default-symbolic",
                    tr("Age rating"),
                    &format!("{age}+"),
                    tr("Minimum recommended age."),
                ));
                facts.set_visible(true);
            }
            if !details.description.is_empty() {
                description.set_text(&details.description);
                description.set_visible(true);
            }
            show_release_history(&releases, details.releases);
            show_project_details(
                &project,
                details.license,
                details.free_software,
                extra.installs_last_month,
                details.links,
                &parent,
            );
            if details.screenshots.is_empty() {
                gallery_status.set_text(tr("No screenshots are available from this repository."));
            } else {
                gallery.remove(&gallery_status);
                bind_gallery(&gallery, details.screenshots);
            }
        }
        Err(_) => gallery_status.set_text(tr("App information could not be loaded.")),
    }
    facts.set_visible(facts.first_child().is_some());
    if remote.flathub {
        show_reviews(&reviews, &app.id, review_version);
    }
    window.set_content(Some(&toolbar));
    window.present();
}

fn detail_list(title: &str) -> (gtk::Box, gtk::ListBox) {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
    section.set_visible(false);
    section.append(&home_label(title, "title-3"));
    let rows = gtk::ListBox::new();
    rows.set_selection_mode(gtk::SelectionMode::None);
    rows.add_css_class("boxed-list");
    section.append(&rows);
    (section, rows)
}

fn detail_row(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(value);
    row.set_subtitle_lines(2);
    row
}

fn show_release_history(container: &gtk::Box, releases: Vec<store::Release>) {
    let mut releases = releases.into_iter();
    let Some(latest) = releases.next() else {
        return;
    };
    let group = gtk::ListBox::new();
    group.set_selection_mode(gtk::SelectionMode::None);
    group.add_css_class("boxed-list");
    let latest = gtk::ListBoxRow::builder()
        .activatable(false)
        .child(&release_card(latest, true))
        .build();
    group.append(&latest);
    let older = releases.collect::<Vec<_>>();
    if !older.is_empty() {
        let history = adw::ExpanderRow::builder()
            .title(tr("Version history"))
            .build();
        for release in older {
            history.add_row(&release_card(release, false));
        }
        group.append(&history);
    }
    container.append(&group);
    container.set_visible(true);
}

fn release_card(release: store::Release, preview: bool) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    card.add_css_class("packlift-store-release");
    let version = tr("Version {version}").replace("{version}", &release.version);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let label = home_label(&version, "heading");
    label.set_hexpand(true);
    header.append(&label);
    let date = release.date.or_else(|| {
        let date = glib::DateTime::from_unix_utc(release.timestamp?).ok()?;
        date.format("%x").ok().map(|value| value.to_string())
    });
    if let Some(date) = date {
        header.append(&home_label(&date, "dim-label"));
    }
    card.append(&header);
    if !release.notes.is_empty() {
        let notes = home_label(&release.notes, "");
        notes.set_selectable(true);
        card.append(&notes);
        if preview
            && (release.notes.chars().nth(220).is_some() || release.notes.lines().count() > 4)
        {
            let limit_notes = |notes: &gtk::Label, limited| {
                notes.set_lines(if limited { 4 } else { -1 });
                notes.set_ellipsize(if limited {
                    gtk::pango::EllipsizeMode::End
                } else {
                    gtk::pango::EllipsizeMode::None
                });
            };
            limit_notes(&notes, true);
            let toggle = gtk::ToggleButton::with_label(tr("Show more"));
            toggle.add_css_class("pill");
            toggle.set_halign(gtk::Align::Center);
            toggle.connect_toggled(move |toggle| {
                let expanded = toggle.is_active();
                limit_notes(&notes, !expanded);
                toggle.set_label(if expanded {
                    tr("Show less")
                } else {
                    tr("Show more")
                });
            });
            card.append(&toggle);
        }
    }
    card
}

fn show_project_details(
    section: &gtk::Box,
    license: String,
    free_software: Option<bool>,
    installs: Option<u64>,
    links: Vec<(&'static str, String)>,
    parent: &glib::WeakRef<adw::ApplicationWindow>,
) {
    if !license.is_empty() || installs.is_some() {
        let card = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        card.set_valign(gtk::Align::Start);
        card.add_css_class("packlift-store-info-card");
        let icon = gtk::Image::from_icon_name("text-x-generic-symbolic");
        icon.set_valign(gtk::Align::Start);
        icon.add_css_class("packlift-store-fact-badge");
        card.append(&icon);
        let information = gtk::Box::new(gtk::Orientation::Vertical, 4);
        information.set_hexpand(true);
        if !license.is_empty() {
            let label = match free_software {
                Some(true) => tr("Free software"),
                Some(false) => tr("Proprietary software"),
                None => tr("License"),
            };
            information.append(&home_label(label, "heading"));
            let value = home_label(&license, "dim-label");
            value.set_selectable(true);
            information.append(&value);
        }
        if let Some(installs) = installs {
            information.append(&home_label(
                &format!("{} · {installs}", tr("Installs last month")),
                "dim-label",
            ));
        }
        card.append(&information);
        section.append(&card);
    }
    if !links.is_empty() {
        let rows = gtk::ListBox::new();
        rows.set_valign(gtk::Align::Start);
        rows.set_selection_mode(gtk::SelectionMode::None);
        rows.add_css_class("boxed-list");
        for (name, url) in links {
            let icon = match name {
                "Donation" | "Donate" => "emblem-favorite-symbolic",
                "Translate" => "preferences-desktop-locale-symbolic",
                "Issue tracker" => "dialog-warning-symbolic",
                "Source code" | "Manifest" => "text-x-script-symbolic",
                _ => "web-browser-symbolic",
            };
            let row = detail_row(tr(name), &url);
            row.set_subtitle_lines(1);
            row.set_activatable(true);
            row.set_tooltip_text(Some(&url));
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
            copy.add_css_class("flat");
            copy.set_valign(gtk::Align::Center);
            copy.set_tooltip_text(Some(tr("Copy link")));
            copy.update_property(&[gtk::accessible::Property::Label(tr("Copy link"))]);
            let address = url.clone();
            copy.connect_clicked(move |button| {
                button.clipboard().set_text(&address);
                button.announce(tr("Link copied"), gtk::AccessibleAnnouncementPriority::Low);
            });
            row.add_suffix(&copy);
            let open = gtk::Image::from_icon_name("go-jump-symbolic");
            row.add_suffix(&open);
            let parent = parent.clone();
            row.connect_activated(move |_| {
                if let Some(window) = parent.upgrade() {
                    let parent = window.downgrade();
                    gtk::UriLauncher::new(&url).launch(
                        Some(&window),
                        gio::Cancellable::NONE,
                        move |result| {
                            if let (Some(window), Err(error)) = (parent.upgrade(), result) {
                                crate::show_error(&window, &error.to_string());
                            }
                        },
                    );
                }
            });
            rows.append(&row);
        }
        section.append(&rows);
    }
    section.set_visible(section.first_child().is_some());
}

#[cfg(test)]
#[test]
fn project_license_is_compact_and_has_no_hover_target_in_the_gap() {
    crate::with_gtk_test(|| {
        adw::init().unwrap();
        let project = gtk::Box::new(gtk::Orientation::Vertical, 12);
        show_project_details(
            &project,
            "Apache-2.0".into(),
            Some(true),
            Some(11_644),
            vec![
                ("Flathub page", "https://flathub.org/apps/example".into()),
                ("Project website", "https://example.org/".into()),
                ("Issue tracker", "https://example.org/issues".into()),
                ("Help", "https://example.org/help".into()),
                ("Source code", "https://example.org/source".into()),
            ],
            &glib::WeakRef::new(),
        );
        let license = project.first_child().and_downcast::<gtk::Box>().unwrap();
        let links = license
            .next_sibling()
            .and_downcast::<gtk::ListBox>()
            .unwrap();
        assert!(project.is_visible());
        assert!(links.next_sibling().is_none());
        assert_eq!(license.orientation(), gtk::Orientation::Horizontal);
        let window = gtk::Window::builder().child(&project).build();
        window.present();
        assert!(project.is_mapped());
        for width in [320, 860] {
            let (_, license_height, _, _) = license.measure(gtk::Orientation::Vertical, width);
            let (_, links_height, _, _) = links.measure(gtk::Orientation::Vertical, width);
            let (_, total_height, _, _) = project.measure(gtk::Orientation::Vertical, width);
            assert!(links_height > license_height);
            assert_eq!(
                total_height,
                license_height + links_height + project.spacing()
            );
            project.allocate(width, total_height, -1, None);
            let bounds = license.compute_bounds(&project).unwrap();
            let gap_y = f64::from(bounds.y() + bounds.height()) + 1.0;
            assert_eq!(
                project.pick(f64::from(width) / 2.0, gap_y, gtk::PickFlags::DEFAULT),
                Some(project.clone().upcast())
            );
            let information = license.last_child().and_downcast::<gtk::Box>().unwrap();
            let value = information
                .first_child()
                .and_then(|heading| heading.next_sibling())
                .and_downcast::<gtk::Label>()
                .unwrap();
            let bounds = value.compute_bounds(&project).unwrap();
            assert!(value.is_selectable());
            assert_eq!(
                project.pick(
                    f64::from(bounds.x()) + 1.0,
                    f64::from(bounds.y()) + 1.0,
                    gtk::PickFlags::DEFAULT
                ),
                Some(value.upcast())
            );
        }
        window.close();
    });
}

fn show_reviews(section: &gtk::Box, id: &str, version: String) {
    section.append(&home_label(tr("Reviews"), "title-3"));
    let status = home_label(tr("Loading reviews…"), "dim-label");
    section.append(&status);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    section.append(&content);
    let (status, content) = (status.downgrade(), content.downgrade());
    let id = id.to_owned();
    let locale = glib::language_names()
        .first()
        .map(ToString::to_string)
        .unwrap_or_else(|| "en_US".into());
    background(
        move || {
            worker()
                .ok()
                .and_then(|runner| store::reviews(&runner, &id, &locale, &version))
        },
        move |summary| {
            let (Some(status), Some(content)) = (status.upgrade(), content.upgrade()) else {
                return;
            };
            let Some(summary) = summary else {
                status.set_text(tr("Reviews are unavailable right now."));
                return;
            };
            if summary.ratings.iter().all(|&count| count == 0) && summary.reviews.is_empty() {
                status.set_text(tr("No reviews available."));
                return;
            }
            status.set_visible(false);
            populate_reviews(&content, summary);
        },
    );
}

fn populate_reviews(content: &gtk::Box, summary: store::ReviewSummary) {
    let total = summary.ratings.into_iter().fold(0u64, u64::saturating_add);
    if total > 0 {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 7);
        card.add_css_class("packlift-store-info-card");
        let star_width = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        let max = summary.ratings.into_iter().max().unwrap_or(1);
        for (index, count) in summary.ratings.into_iter().enumerate().rev() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let bar = gtk::ProgressBar::new();
            bar.set_hexpand(true);
            bar.set_valign(gtk::Align::Center);
            bar.set_fraction(count as f64 / max as f64);
            let label = tr("{stars} stars · {count} ratings")
                .replace("{stars}", &(index + 1).to_string())
                .replace("{count}", &count.to_string());
            bar.set_tooltip_text(Some(&label));
            bar.update_property(&[gtk::accessible::Property::Label(&label)]);
            row.append(&bar);
            let stars = gtk::Label::new(Some(&"★".repeat(index + 1)));
            stars.set_xalign(0.0);
            stars.add_css_class("packlift-review-stars");
            star_width.add_widget(&stars);
            row.append(&stars);
            card.append(&row);
        }
        let label = if total == 1 {
            tr("1 rating").to_owned()
        } else {
            tr("{count} ratings").replace("{count}", &total.to_string())
        };
        card.append(&home_label(&label, "dim-label"));
        content.append(&card);
    }
    let mut reviews = summary.reviews.into_iter();
    let Some(first) = reviews.next() else {
        content.append(&home_label(
            tr("No written reviews available."),
            "dim-label",
        ));
        return;
    };
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    let row = gtk::ListBoxRow::builder()
        .activatable(false)
        .child(&review_card(first))
        .build();
    list.append(&row);
    if reviews.len() != 0 {
        let expander = adw::ExpanderRow::builder()
            .title(tr("More reviews"))
            .build();
        for review in reviews {
            expander.add_row(&review_card(review));
        }
        list.append(&expander);
    }
    content.append(&list);
}

fn review_card(review: store::AppReview) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 7);
    card.add_css_class("packlift-store-release");
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let stars = home_label(&"★".repeat(review.stars), "packlift-review-stars");
    stars.set_single_line_mode(true);
    stars.update_property(&[gtk::accessible::Property::Label(
        &tr("{count} out of 5 stars").replace("{count}", &review.stars.to_string()),
    )]);
    header.append(&stars);
    if let Some(date) = review
        .timestamp
        .and_then(|timestamp| glib::DateTime::from_unix_utc(timestamp).ok())
        .and_then(|date| date.format("%x").ok())
    {
        let date = home_label(&date, "dim-label");
        date.set_hexpand(true);
        date.set_xalign(1.0);
        header.append(&date);
    }
    card.append(&header);
    if !review.title.is_empty() {
        card.append(&home_label(&review.title, "heading"));
    }
    if !review.author.is_empty() {
        card.append(&home_label(&review.author, "dim-label"));
    }
    if !review.body.is_empty() {
        let body = home_label(&review.body, "");
        body.set_selectable(true);
        card.append(&body);
    }
    card
}

#[cfg(test)]
#[test]
fn review_comments_follow_the_ratings_without_reserved_space() {
    crate::with_gtk_test(|| {
        adw::init().unwrap();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let comment = |body: &str| store::AppReview {
            stars: 5,
            title: "Works well".into(),
            body: body.into(),
            author: "Reviewer".into(),
            timestamp: None,
        };
        populate_reviews(
            &content,
            store::ReviewSummary {
                ratings: [5, 0, 0, 4, 16],
                reviews: vec![
                    comment(&"This is a long comment about the application. ".repeat(20)),
                    comment("This comment can be opened with More reviews."),
                ],
            },
        );
        let ratings = content.first_child().and_downcast::<gtk::Box>().unwrap();
        let list = ratings
            .next_sibling()
            .and_downcast::<gtk::ListBox>()
            .unwrap();
        let more = list
            .row_at_index(1)
            .and_downcast::<adw::ExpanderRow>()
            .unwrap();
        assert!(!more.is_expanded());
        for width in [320, 860] {
            let (_, ratings_height, _, _) = ratings.measure(gtk::Orientation::Vertical, width);
            let (_, list_height, _, _) = list.measure(gtk::Orientation::Vertical, width);
            let (_, total_height, _, _) = content.measure(gtk::Orientation::Vertical, width);
            assert_eq!(
                total_height,
                ratings_height + list_height + content.spacing()
            );
        }

        let ratings_only = gtk::Box::new(gtk::Orientation::Vertical, 12);
        populate_reviews(
            &ratings_only,
            store::ReviewSummary {
                ratings: [5, 0, 0, 4, 16],
                reviews: Vec::new(),
            },
        );
        let message = ratings_only
            .last_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(message.text(), tr("No written reviews available."));
        assert_eq!(message.prev_sibling(), ratings_only.first_child());
    });
}

#[cfg(test)]
#[test]
fn favorite_control_is_a_compact_icon_button() {
    crate::with_gtk_test(|| {
        let button = gtk::Button::new();
        style_favorite_button(&button);
        assert!(button.has_css_class("flat"));
        assert!(button.has_css_class("circular"));
        assert_eq!(button.width_request(), 36);
        assert_eq!(button.height_request(), 36);
    });
}

#[cfg(test)]
#[test]
fn app_detail_progress_uses_the_full_hero_width() {
    crate::with_gtk_test(|| {
        let hero = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let progress = store_detail_progress_slot(&hero);
        assert_eq!(progress.parent(), Some(hero.clone().upcast()));
        assert!(progress.hexpands());
        assert_eq!(progress.width_request(), -1);
        assert!(!progress.is_visible());
    });
}

fn merge_catalog_remotes(user: Vec<Remote>, system: Vec<Remote>) -> Vec<Remote> {
    let mut remotes = user;
    for remote in system {
        if !remotes.iter().any(|existing| {
            existing.destination == remote.destination
                && existing.name == remote.name
                && existing.url == remote.url
        }) {
            remotes.push(remote);
        }
    }
    remotes.sort_by_cached_key(|remote| (!remote.flathub, remote.title.to_lowercase()));
    remotes
}

fn load_detail_sources(
    remote: &Remote,
    app: &CatalogApp,
    section: gtk::Box,
    rows: gtk::ListBox,
    loaded: impl FnOnce(Vec<StoreChoice>) + 'static,
) {
    let source = remote.clone();
    let candidate = app.clone();
    background(
        move || {
            worker().map(|runner| {
                std::thread::scope(|tasks| {
                    let user = tasks.spawn(|| {
                        store::install_choices(&runner, &source, &candidate, Destination::User)
                    });
                    let system =
                        store::install_choices(&runner, &source, &candidate, Destination::System);
                    user.join()
                        .unwrap_or_default()
                        .into_iter()
                        .chain(system)
                        .collect::<Vec<_>>()
                })
            })
        },
        move |result| {
            let Ok(choices) = result else {
                return;
            };
            section.set_visible(!choices.is_empty());
            for (remote, _) in &choices {
                let row = detail_row(&remote.label(), &remote.url);
                let scope = match remote.destination {
                    Destination::User => tr("For my account"),
                    Destination::System => tr("For the system"),
                };
                let scope = gtk::Label::new(Some(scope));
                scope.add_css_class("dim-label");
                scope.set_valign(gtk::Align::Center);
                row.add_suffix(&scope);
                rows.append(&row);
            }
            loaded(choices);
        },
    );
}

fn store_fact(icon: &str, label: &str, value: &str, description: &str) -> gtk::FlowBoxChild {
    let child = gtk::FlowBoxChild::new();
    child.set_focusable(false);
    child.set_child(Some(&fact_content(icon, label, value, description)));
    child
}

fn fact_content(icon: &str, label: &str, value: &str, description: &str) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.add_css_class("packlift-store-fact-content");
    content.set_size_request(164, -1);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    badge.set_halign(gtk::Align::Center);
    badge.add_css_class("packlift-store-fact-badge");
    badge.append(&gtk::Image::from_icon_name(icon));
    badge.append(&home_label(value, "heading"));
    content.append(&badge);
    let heading = home_label(label, "heading");
    heading.set_halign(gtk::Align::Center);
    heading.set_justify(gtk::Justification::Center);
    content.append(&heading);
    let description = home_label(description, "caption");
    description.set_halign(gtk::Align::Center);
    description.set_justify(gtk::Justification::Center);
    description.set_max_width_chars(23);
    content.append(&description);
    content
}

fn permissions_fact(groups: Vec<(&'static str, String)>) -> gtk::FlowBoxChild {
    let broad_files = groups.iter().any(|(label, access)| {
        *label == "Files"
            && access.split(',').any(|path| {
                matches!(
                    path.trim().split(':').next(),
                    Some("host" | "home" | "host-os" | "host-etc")
                )
            })
    });
    let description = if broad_files {
        tr("Requests access to your home folder or other system files.")
    } else {
        tr("See what the app can access.")
    };
    let button = gtk::MenuButton::new();
    button.add_css_class("packlift-store-fact-button");
    button.set_child(Some(&fact_content(
        "security-high-symbolic",
        tr("Permissions"),
        if broad_files {
            tr("File access")
        } else {
            tr("Details")
        },
        description,
    )));
    let popover = gtk::Popover::new();
    button.set_popover(Some(&popover));
    let child = gtk::FlowBoxChild::new();
    child.set_focusable(false);
    child.set_child(Some(&button));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(4);
    content.set_margin_bottom(4);
    content.set_margin_start(4);
    content.set_margin_end(4);
    content.append(&home_label(tr("Permissions"), "heading"));
    if groups.is_empty() {
        let info = home_label(tr("No permissions listed by the repository"), "dim-label");
        info.set_max_width_chars(32);
        content.append(&info);
    } else {
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 8);
        for (label, access) in groups {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
            row.append(&home_label(tr(label), "heading"));
            let details = home_label(&access, "dim-label");
            details.set_max_width_chars(36);
            details.set_selectable(true);
            row.append(&details);
            rows.append(&row);
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::External)
            .min_content_width(260)
            .max_content_width(340)
            .max_content_height(320)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .child(&rows)
            .build();
        content.append(&scroll);
    }
    popover.set_child(Some(&content));
    child
}

fn app_card(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    remote: Remote,
    app: CatalogApp,
    color: usize,
) -> gtk::Button {
    catalog_app_card(window, remote, app, color, false)
}

fn catalog_app_card(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    remote: Remote,
    app: CatalogApp,
    color: usize,
    featured: bool,
) -> gtk::Button {
    let button = gtk::Button::builder().hexpand(true).build();
    button.add_css_class("packlift-store-card");
    button.set_widget_name(&app.id);
    button.set_size_request(190, if featured { 110 } else { 76 });
    if featured {
        button.add_css_class("packlift-showcase-card");
    }
    button.update_property(&[gtk::accessible::Property::Label(&app.name)]);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, if featured { 16 } else { 12 });
    content.set_valign(gtk::Align::Center);
    let (icon_size, frame_size) = if featured { (56, 70) } else { (40, 52) };
    content.append(&catalog_icon_frame(&app, icon_size, frame_size));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_hexpand(true);
    let name = home_label(&app.name, "heading");
    name.set_lines(1);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.set_max_width_chars(22);
    let summary = home_label(
        if app.summary.is_empty() {
            &app.id
        } else {
            &app.summary
        },
        "dim-label",
    );
    summary.set_lines(2);
    summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
    summary.set_max_width_chars(if featured { 23 } else { 25 });
    text.append(&name);
    text.append(&summary);
    content.append(&text);
    button.set_child(Some(&content));
    let window = window.clone();
    button.connect_clicked(move |_| {
        if let Some(window) = window.upgrade() {
            show_app(&window, &remote, &app, color);
        }
    });
    button
}

const HUE_COUNT: usize = 8;
const APP_COLORS: [&str; HUE_COUNT * 4] = [
    "#175de0", "#00877d", "#139747", "#d08805", "#d6580d", "#cc193e", "#c41b85", "#7337d1",
    "#087fb8", "#057b58", "#6b9608", "#b89208", "#da4322", "#b91557", "#b321a2", "#5540d7",
    "#254bbf", "#0495a0", "#07904f", "#c27008", "#e04c36", "#b91436", "#cb288e", "#9026c5",
    "#2d6ac8", "#138e77", "#4a9f16", "#c18c16", "#c74917", "#d32b60", "#a829bd", "#674fce",
];

pub(super) fn app_color_styles() -> String {
    APP_COLORS
        .iter()
        .enumerate()
        .map(|(index, color)| {
            format!(".packlift-store-tint.color-{index} {{ background-color: mix(@card_bg_color, {color}, 0.14); }}\n")
        })
        .collect()
}

fn app_color(app_id: &str) -> usize {
    CARD_COLORS.with(|random| random.hash_one(app_id) as usize % APP_COLORS.len())
}

fn tint_app_card(widget: &impl IsA<gtk::Widget>, color: usize) {
    widget.add_css_class("packlift-store-tint");
    widget.add_css_class(&format!("color-{color}"));
}

fn catalog_icon_frame(app: &CatalogApp, icon_size: i32, frame_size: i32) -> gtk::Box {
    let frame = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    frame.add_css_class("packlift-store-card-icon");
    frame.set_size_request(frame_size, frame_size);
    frame.set_hexpand(false);
    frame.set_valign(gtk::Align::Center);
    let icon = catalog_icon(app, icon_size);
    icon.set_hexpand(true);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    frame.append(&icon);
    frame
}

struct FeaturedApp {
    remote: Remote,
    app: CatalogApp,
    image: gtk::gdk::Texture,
    caption: String,
}

fn featured_app(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    featured: &FeaturedApp,
    color: usize,
) -> gtk::Button {
    let FeaturedApp {
        remote,
        app,
        image,
        caption,
    } = featured;
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    let intro = gtk::Box::new(gtk::Orientation::Vertical, 8);
    intro.set_hexpand(true);
    intro.set_halign(gtk::Align::Center);
    intro.set_valign(gtk::Align::Center);
    let icon = catalog_icon_frame(app, 48, 60);
    icon.set_halign(gtk::Align::Start);
    intro.append(&icon);
    let name = home_label(&app.name, "title-1");
    name.set_max_width_chars(24);
    intro.append(&name);
    let summary = home_label(&app.summary, "dim-label");
    summary.set_max_width_chars(30);
    if !app.summary.is_empty() {
        intro.append(&summary);
    }
    hero.append(&intro);

    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .height_request(208)
        .hexpand(true)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    picture.add_css_class("packlift-store-preview");
    picture.set_overflow(gtk::Overflow::Hidden);
    picture.set_paintable(Some(image));
    if !caption.is_empty() {
        picture.set_alternative_text(Some(caption));
    }
    hero.append(&picture);

    let remote = remote.clone();
    let app = app.clone();
    let parent = window.clone();
    let banner = gtk::Button::new();
    banner.add_css_class("packlift-store-feature");
    tint_app_card(&banner, color);
    banner.set_hexpand(true);
    banner.set_cursor_from_name(Some("pointer"));
    banner.set_child(Some(&hero));
    banner.update_property(&[
        gtk::accessible::Property::Label(&app.name),
        gtk::accessible::Property::Description(&app.summary),
    ]);
    banner.connect_clicked(move |_| {
        if let Some(window) = parent.upgrade() {
            show_app(&window, &remote, &app, color);
        }
    });
    banner
}

type IconKey = (CatalogIcon, String);
type IconTarget = (glib::WeakRef<gtk::Image>, i32);

#[derive(Default)]
struct IconQueue {
    ready: HashMap<IconKey, gtk::gdk::Texture>,
    pending: HashMap<IconKey, Vec<IconTarget>>,
    queue: VecDeque<IconKey>,
    active: usize,
    scheduled: bool,
}

thread_local! {
    static ICONS: RefCell<IconQueue> = RefCell::new(IconQueue::default());
}

fn catalog_icon(app: &CatalogApp, size: i32) -> gtk::Image {
    let has_icon = gtk::gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(&app.id));
    let image = if has_icon {
        gtk::Image::from_icon_name(&app.id)
    } else {
        crate::fallback_icon_image(&app.id, size)
    };
    image.set_pixel_size(size);
    image.set_size_request(size, size);
    if let Some(source) = app.icon.clone() {
        let key = (source, app.id.clone());
        // Cache hits must be painted before mapping so the fallback does not flash.
        let ready = ICONS.with_borrow(|icons| icons.ready.get(&key).cloned());
        if let Some(texture) = ready {
            paint_icon(&image, &texture, size);
        } else {
            queue_icon(&image, size, &key);
            image.connect_map(move |image| queue_icon(image, size, &key));
        }
    }
    image
}

fn queue_icon(image: &gtk::Image, size: i32, key: &IconKey) {
    let ready = ICONS.with_borrow_mut(|icons| {
        if let Some(texture) = icons.ready.get(key) {
            return Some(texture.clone());
        }
        match icons.pending.entry(key.clone()) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry
                    .get_mut()
                    .retain(|(target, _)| target.upgrade().is_some_and(|target| target != *image));
                entry.get_mut().push((image.downgrade(), size));
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(vec![(image.downgrade(), size)]);
                icons.queue.push_back(key.clone());
            }
        }
        if !icons.scheduled {
            icons.scheduled = true;
            glib::idle_add_local_once(load_queued_icons);
        }
        None
    });
    if let Some(texture) = ready {
        paint_icon(image, &texture, size);
    }
}

fn load_queued_icons() {
    const MAX_ACTIVE: usize = 6;
    let jobs = ICONS.with_borrow_mut(|icons| {
        icons.scheduled = false;
        let mut jobs = Vec::new();
        while icons.active < MAX_ACTIVE && !icons.queue.is_empty() {
            let visible = icons.queue.iter().position(|key| {
                icons.pending[key]
                    .iter()
                    .filter_map(|(image, _)| image.upgrade())
                    .any(|image| media_is_visible(&image))
            });
            let key = icons.queue.remove(visible.unwrap_or(0)).unwrap();
            if icons.pending[&key]
                .iter()
                .all(|(image, _)| image.upgrade().is_none())
            {
                icons.pending.remove(&key);
                continue;
            }
            icons.active += 1;
            jobs.push(key);
        }
        jobs
    });
    for key in jobs {
        let (source, id) = key.clone();
        glib::MainContext::default().spawn_local(async move {
            let bytes = match ICON_POOL.push_future(move || {
                static RUNNER: std::sync::OnceLock<Runner> = std::sync::OnceLock::new();
                if RUNNER.get().is_none() {
                    let _ = RUNNER.set(worker().ok()?);
                }
                store::catalog_icon_bytes(RUNNER.get()?, &source, &id)
            }) {
                Ok(job) => job.await.ok().flatten(),
                Err(_) => None,
            };
            let texture = bytes.and_then(decode_catalog_icon);
            let targets = ICONS.with_borrow_mut(|icons| {
                icons.active -= 1;
                if let Some(texture) = &texture {
                    if icons.ready.len() >= 160 {
                        if let Some(old_key) = icons.ready.keys().next().cloned() {
                            icons.ready.remove(&old_key);
                        }
                    }
                    icons.ready.insert(key.clone(), texture.clone());
                }
                icons.pending.remove(&key).unwrap_or_default()
            });
            if let Some(texture) = texture {
                for (image, size) in targets {
                    if let Some(image) = image.upgrade() {
                        paint_icon(&image, &texture, size);
                    }
                }
            }
            load_queued_icons();
        });
    }
}

fn decode_catalog_icon(bytes: Vec<u8>) -> Option<gtk::gdk::Texture> {
    gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
}

fn paint_icon(image: &gtk::Image, texture: &gtk::gdk::Texture, size: i32) {
    image.set_paintable(Some(texture));
    image.set_pixel_size(size);
}

fn media_is_visible(widget: &impl IsA<gtk::Widget>) -> bool {
    if !widget.is_mapped() {
        return false;
    }
    let mut ancestor = widget.parent();
    while let Some(parent) = ancestor {
        if parent.is::<gtk::ScrolledWindow>()
            && !widget.compute_bounds(&parent).is_some_and(|bounds| {
                bounds.x() + bounds.width() > 0.0
                    && bounds.x() < parent.width() as f32
                    && bounds.y() + bounds.height() > 0.0
                    && bounds.y() < parent.height() as f32
            })
        {
            return false;
        }
        ancestor = parent.parent();
    }
    true
}

struct InstallSource {
    remote: Remote,
    scopes: [Option<StoreChoice>; 2],
}

fn same_repository(left: &Remote, right: &Remote) -> bool {
    (left.flathub && right.flathub)
        || (left.url.trim_end_matches('/') == right.url.trim_end_matches('/')
            && (!left.url.is_empty() || left.name == right.name))
}

fn bind_install_menu(
    repository: &gtk::DropDown,
    install: &gtk::MenuButton,
    preferred: &Remote,
    choices: Vec<StoreChoice>,
    install_app: impl Fn(Remote, CatalogApp) + Clone + 'static,
) {
    let mut sources: Vec<InstallSource> = Vec::new();
    for choice in choices {
        let remote = &choice.0;
        let index = sources
            .iter()
            .position(|source| same_repository(&source.remote, remote))
            .unwrap_or_else(|| {
                sources.push(InstallSource {
                    remote: remote.clone(),
                    scopes: [None, None],
                });
                sources.len() - 1
            });
        let scope = usize::from(remote.destination == Destination::System);
        if sources[index].scopes[scope].is_none() {
            sources[index].scopes[scope] = Some(choice);
        }
    }
    if sources.is_empty() {
        repository.set_model(None::<&gtk::StringList>);
        install.set_tooltip_text(Some(tr("No repositories offer this app.")));
        return;
    }
    let labels = sources
        .iter()
        .map(|source| source.remote.label())
        .collect::<Vec<_>>();
    let labels = labels.iter().map(String::as_str).collect::<Vec<_>>();
    let selected = sources
        .iter()
        .position(|source| same_repository(&source.remote, preferred))
        .unwrap_or(0);
    repository.set_model(Some(&gtk::StringList::new(&labels)));
    repository.set_selected(selected as u32);
    repository.set_sensitive(true);
    let button = install.downgrade();
    let update = move |repository: &gtk::DropDown| {
        if let (Some(button), Some(source)) = (
            button.upgrade(),
            sources.get(repository.selected() as usize),
        ) {
            button.set_popover(Some(&install_scope_popover(source, install_app.clone())));
            button.set_sensitive(true);
            if button.is_mapped() && button.root().is_some_and(|root| root.focus().is_none()) {
                button.grab_focus();
            }
        }
    };
    update(repository);
    repository.connect_selected_notify(update);
}

#[test]
fn repository_switch_selects_only_the_requested_toolbox_package() {
    crate::with_gtk_test(|| {
        use packlift::distributions::{choices, Distribution};
        let repository = gtk::DropDown::from_strings(&[]);
        let install = gtk::MenuButton::new();
        let selected = Rc::new(Cell::new(None));
        let result = selected.clone();
        bind_install_menu(
            &repository,
            &install,
            &Distribution::Fedora.remote(),
            choices("org.videolan.VLC"),
            move |remote, app| {
                assert_eq!(app.reference, "vlc");
                result.set(remote.distribution);
            },
        );
        assert_eq!(repository.model().unwrap().n_items(), 2);
        repository.set_selected(1);
        let options = install.popover().unwrap().child().unwrap();
        let button = options
            .first_child()
            .unwrap()
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .unwrap();
        assert!(button.next_sibling().is_none());
        button.emit_clicked();
        assert_eq!(selected.get(), Some(Distribution::Ubuntu));
    });
}

fn install_scope_popover(
    source: &InstallSource,
    install_app: impl Fn(Remote, CatalogApp) + Clone + 'static,
) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.set_offset(-56, 0);
    let options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    options.set_margin_top(4);
    options.set_margin_bottom(4);
    options.set_margin_start(4);
    options.set_margin_end(4);
    let heading = home_label(tr("Install scope"), "heading");
    heading.set_margin_start(4);
    options.append(&heading);
    let destinations = [
        (
            tr("For my account"),
            "avatar-default-symbolic",
            tr("Available only to your Linux account."),
        ),
        (
            tr("For the system"),
            "computer-symbolic",
            tr("Available to everyone on this computer. May require authorization."),
        ),
    ];
    for ((label, icon, description), choice) in destinations.into_iter().zip(&source.scopes) {
        let available = choice.is_some();
        let description = if available {
            description
        } else {
            tr("Unavailable from this repository.")
        };
        let button = if let Some(distro) = source.remote.distribution {
            let Some((_, app)) = choice else { continue };
            scope_option(
                tr("Install in Toolbx"),
                "package-x-generic-symbolic",
                &format!(
                    "{} · flatapk-{}\n{}",
                    app.reference,
                    distro.family(),
                    tr("Downloads the container if needed.")
                ),
            )
        } else {
            scope_option(label, icon, description)
        };
        button.set_sensitive(available);
        if let Some((remote, candidate)) = choice.clone() {
            let install_app = install_app.clone();
            let popover = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                    install_app(remote.clone(), candidate.clone());
                }
            });
        }
        options.append(&button);
    }
    if source
        .scopes
        .iter()
        .flatten()
        .any(|(remote, _)| remote.flathub && remote.name.is_empty())
    {
        let note = home_label(
            tr("Packlift will add Flathub to the selected scope if needed."),
            "dim-label",
        );
        note.set_max_width_chars(32);
        note.set_margin_start(4);
        options.append(&note);
    }
    popover.set_child(Some(&options));
    popover
}

fn install_store_app(
    window: &adw::ApplicationWindow,
    progress: &gtk::Box,
    source: Remote,
    candidate: CatalogApp,
) {
    let Some(application) = window.application().and_downcast::<adw::Application>() else {
        return;
    };
    run_job_with_progress(
        &application,
        window,
        &format!("{} · {}", tr("Installing program"), candidate.name),
        Some(progress),
        move |log| {
            if let Some(distro) = source.distribution {
                return crate::installer_with_output(log)?
                    .install_catalog_package(distro, &candidate.id, &candidate.reference, false)
                    .map(Some);
            }
            let runner = Runner::new(None, log)?;
            store::install(&runner, &source, &candidate)?;
            let scope = match source.destination {
                Destination::User => "user",
                Destination::System => "system",
            };
            runner.write("Refreshing Flatpak state");
            let installed = crate::installer()
                .and_then(|manager| manager.flatpak_app_installations(&candidate.id))
                .unwrap_or_default();
            let expected = candidate.reference.trim_start_matches("app/");
            let mut matches = installed.into_iter().filter(|record| {
                record["flatpak_scope"].as_str() == Some(scope)
                    && (expected == candidate.id || record["target"].as_str() == Some(expected))
            });
            let record = match (matches.next(), matches.next()) {
                (Some(record), None) => record,
                _ => json!({
                    "name": candidate.name, "method": "flatpak", "flatpak_app_id": candidate.id,
                }),
            };
            Ok(Some(record))
        },
    );
}

fn scope_option(label: &str, icon: &str, description: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("packlift-scope-option");
    button.update_property(&[
        gtk::accessible::Property::Label(label),
        gtk::accessible::Property::Description(description),
    ]);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let icon = gtk::Image::from_icon_name(icon);
    icon.add_css_class("packlift-scope-icon");
    icon.set_valign(gtk::Align::Center);
    row.append(&icon);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&home_label(label, "heading"));
    let subtitle = home_label(description, "dim-label");
    subtitle.set_max_width_chars(29);
    text.append(&subtitle);
    row.append(&text);
    button.set_child(Some(&row));
    button
}

fn uninstall_scope_popover(
    window: &glib::WeakRef<adw::ApplicationWindow>,
    progress: &glib::WeakRef<gtk::Box>,
    app_name: &str,
    records: Vec<Value>,
) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.set_offset(-56, 0);
    let options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    options.set_margin_top(4);
    options.set_margin_bottom(4);
    options.set_margin_start(4);
    options.set_margin_end(4);
    let title = tr("Uninstall {app}?").replace("{app}", app_name);
    let heading = home_label(&title, "heading");
    heading.set_max_width_chars(32);
    options.append(&heading);

    let labels = records
        .iter()
        .map(|record| {
            let scope = crate::flatpak_scope_label(record);
            match record["target"]
                .as_str()
                .and_then(|reference| reference.split_once('/'))
            {
                Some((_, details)) => format!("{scope} · {details}"),
                None => scope,
            }
        })
        .collect::<Vec<_>>();
    let scope = if labels.len() == 1 {
        let label = home_label(&labels[0], "dim-label");
        label.set_max_width_chars(32);
        options.append(&label);
        None
    } else {
        let strings = labels.iter().map(String::as_str).collect::<Vec<_>>();
        let scope = gtk::DropDown::from_strings(&strings);
        options.append(&labeled_control(tr("Installation to remove"), &scope));
        Some(scope)
    };

    let records = Rc::new(records);
    for (delete_data, icon, label, description) in [
        (false, "folder-symbolic", tr("Keep app data"), tr("Keep saved data and settings for a future installation.")),
        (true, "user-trash-symbolic", tr("Delete app data"), tr("This permanently deletes saved data and settings for this app in your account, including data shared with other installations of the same app.")),
    ] {
        let button = scope_option(label, icon, description);
        if delete_data {
            button.add_css_class("destructive-action");
        }
        let (window, progress, popover, records) = (
            window.clone(), progress.clone(), popover.downgrade(), records.clone(),
        );
        let scope = scope.as_ref().map(ObjectExt::downgrade);
        button.connect_clicked(move |_| {
            let (Some(window), Some(progress), Some(popover)) =
                (window.upgrade(), progress.upgrade(), popover.upgrade())
            else { return; };
            let index = if let Some(scope) = &scope {
                let Some(scope) = scope.upgrade() else { return; };
                scope.selected() as usize
            } else { 0 };
            let Some(record) = records.get(index).cloned() else { return; };
            let Some(application) = window.application().and_downcast::<adw::Application>() else { return; };
            popover.popdown();
            run_job_with_progress(
                &application,
                &window,
                &format!("{} · {}", tr("Removing from your library"), record["name"].as_str().unwrap_or(tr("Program"))),
                Some(&progress),
                move |log| {
                    let manager = crate::installer_with_output(log)?;
                    if delete_data {
                        manager.uninstall_removing_data(&record)?;
                    } else {
                        manager.uninstall(&record)?;
                    }
                    Ok(None)
                },
            );
        });
        options.append(&button);
    }
    popover.set_child(Some(&options));
    popover
}

fn bind_gallery(gallery: &gtk::Box, shots: Vec<Screenshot>) {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let heading = home_label(tr("Screenshots"), "title-3");
    heading.set_hexpand(true);
    header.append(&heading);
    let previous = gtk::Button::from_icon_name("go-previous-symbolic");
    let next = gtk::Button::from_icon_name("go-next-symbolic");
    for (button, name) in [(&previous, tr("Previous")), (&next, tr("Next"))] {
        button.set_tooltip_text(Some(name));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        header.append(button);
    }
    gallery.append(&header);

    let single = shots.len() == 1;
    let previews = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    for shot in &shots {
        let frame = screenshot_frame(shot, single);
        frame.set_hexpand(single);
        previews.append(&frame);
    }
    let viewport = gtk::Viewport::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    if single {
        let layout = adw::Clamp::builder()
            .maximum_size(820)
            .child(&previews)
            .build();
        viewport.set_child(Some(&layout));
    } else {
        viewport.set_child(Some(&previews));
    }
    let strip = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(if single {
            gtk::PolicyType::Never
        } else {
            gtk::PolicyType::Automatic
        })
        .overlay_scrolling(false)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&viewport)
        .build();
    gallery.append(&strip);

    let adjustment = strip.hadjustment();
    for (button, direction) in [(&previous, -1.0), (&next, 1.0)] {
        let scroll = adjustment.downgrade();
        button.connect_clicked(move |_| {
            if let Some(scroll) = scroll.upgrade() {
                scroll.set_value(scroll.value() + direction * scroll.page_size() * 0.8);
            }
        });
    }
    let (previous, next) = (previous.downgrade(), next.downgrade());
    let update = move |scroll: &gtk::Adjustment| {
        let (Some(previous), Some(next)) = (previous.upgrade(), next.upgrade()) else {
            return;
        };
        let lower = scroll.lower();
        let upper = scroll.upper() - scroll.page_size();
        let scrollable = upper - lower > 1.0;
        let back = scroll.value() - lower > 1.0;
        let forward = upper - scroll.value() > 1.0;
        if previous.has_focus() && !back && forward {
            next.set_sensitive(true);
            next.grab_focus();
        } else if next.has_focus() && !forward && back {
            previous.set_sensitive(true);
            previous.grab_focus();
        }
        previous.set_visible(scrollable);
        next.set_visible(scrollable);
        previous.set_sensitive(back);
        next.set_sensitive(forward);
    };
    update(&adjustment);
    adjustment.connect_changed(update.clone());
    adjustment.connect_value_changed(update);
}

fn screenshot_frame(shot: &Screenshot, single: bool) -> gtk::Box {
    const THUMBNAIL_HEIGHT: i32 = 260;
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .build();
    let name = if shot.caption.is_empty() {
        tr("Screenshots")
    } else {
        &shot.caption
    };
    picture.set_alternative_text(Some(name));
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("packlift-store-shot");
    overlay.set_overflow(gtk::Overflow::Hidden);
    let canvas = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    if single {
        canvas.set_height_request(392);
    } else {
        let width = (shot.aspect_ratio.unwrap_or(1.6) * f64::from(THUMBNAIL_HEIGHT))
            .round()
            .clamp(118.0, 540.0) as i32;
        canvas.set_size_request(width, THUMBNAIL_HEIGHT);
    }
    overlay.set_child(Some(&canvas));
    overlay.add_overlay(&picture);
    frame.append(&overlay);
    let caption = gtk::Label::new(Some(tr("Loading screenshots…")));
    caption.add_css_class("dim-label");
    if single {
        caption.set_wrap(true);
        caption.set_lines(2);
        caption.set_size_request(-1, 40);
    } else {
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption.set_lines(1);
        caption.set_size_request(-1, 20);
        caption.set_max_width_chars(22);
        caption.set_tooltip_text((!shot.caption.is_empty()).then_some(shot.caption.as_str()));
    }
    frame.append(&caption);
    let (url, fallback) = if single && shot.large_url != shot.url {
        (shot.large_url.clone(), Some(shot.url.clone()))
    } else {
        (shot.url.clone(), None)
    };
    let text = shot.caption.clone();
    let status = caption.downgrade();
    load_screenshot(&picture, url, fallback, move |picture, texture| {
        let Some(caption) = status.upgrade() else {
            return;
        };
        if let Some(texture) = texture {
            picture.set_paintable(Some(texture));
            caption.set_text(&text);
        } else {
            caption.set_text(tr("Screenshots could not be loaded."));
        }
    });
    frame
}

type ScreenshotLoaded = Box<dyn FnOnce(&gtk::Picture, Option<&gtk::gdk::Texture>)>;

struct ScreenshotRequest {
    picture: glib::WeakRef<gtk::Picture>,
    loaded: ScreenshotLoaded,
}

#[derive(Default)]
struct ScreenshotQueue {
    ready: VecDeque<(String, gtk::gdk::Texture)>,
    pending: HashMap<String, Vec<ScreenshotRequest>>,
    queue: VecDeque<(String, Option<String>)>,
    active: usize,
    scheduled: bool,
}

thread_local! {
    static SCREENSHOTS: RefCell<ScreenshotQueue> = RefCell::new(ScreenshotQueue::default());
}

fn load_screenshot(
    picture: &gtk::Picture,
    url: String,
    fallback: Option<String>,
    loaded: impl FnOnce(&gtk::Picture, Option<&gtk::gdk::Texture>) + 'static,
) {
    let cached = SCREENSHOTS.with_borrow_mut(|queue| {
        let index = queue.ready.iter().position(|(key, _)| *key == url)?;
        let entry = queue.ready.remove(index)?;
        let texture = entry.1.clone();
        queue.ready.push_back(entry);
        Some(texture)
    });
    if let Some(texture) = cached {
        loaded(picture, Some(&texture));
        return;
    }
    SCREENSHOTS.with_borrow_mut(|queue| {
        let pending = queue.pending.entry(url.clone()).or_insert_with(|| {
            queue.queue.push_back((url, fallback));
            Vec::new()
        });
        pending.push(ScreenshotRequest {
            picture: picture.downgrade(),
            loaded: Box::new(loaded),
        });
        if !queue.scheduled {
            queue.scheduled = true;
            glib::idle_add_local_once(pump_screenshots);
        }
    });
}

fn pump_screenshots() {
    const MAX_ACTIVE: usize = 4;
    let jobs = SCREENSHOTS.with_borrow_mut(|queue| {
        queue.scheduled = false;
        let mut jobs = Vec::new();
        while queue.active < MAX_ACTIVE && !queue.queue.is_empty() {
            let first = queue.queue.iter().position(|(url, _)| {
                queue.pending[url]
                    .iter()
                    .filter_map(|request| request.picture.upgrade())
                    .any(|picture| media_is_visible(&picture))
            });
            let (url, fallback) = queue.queue.remove(first.unwrap_or(0)).unwrap();
            if queue.pending[&url]
                .iter()
                .all(|request| request.picture.upgrade().is_none())
            {
                queue.pending.remove(&url);
                continue;
            }
            queue.active += 1;
            jobs.push((url, fallback));
        }
        jobs
    });
    for (url, fallback) in jobs {
        let download = url.clone();
        background(
            move || {
                let runner = worker()?;
                match store::screenshot_bytes(&runner, &download) {
                    Ok(bytes) => Ok((bytes, true)),
                    Err(error) => fallback.map_or(Err(error), |fallback| {
                        store::screenshot_bytes(&runner, &fallback).map(|bytes| (bytes, false))
                    }),
                }
            },
            move |result: packlift::core::Result<(Vec<u8>, bool)>| {
                let texture = result.ok().and_then(|(bytes, full_quality)| {
                    let stream =
                        gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
                    gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
                        &stream,
                        2048,
                        2048,
                        true,
                        gio::Cancellable::NONE,
                    )
                    .ok()
                    .map(|pixbuf| (gtk::gdk::Texture::for_pixbuf(&pixbuf), full_quality))
                });
                let pending = SCREENSHOTS.with_borrow_mut(|queue| {
                    queue.active -= 1;
                    if let Some((texture, true)) = &texture {
                        queue.ready.push_back((url.clone(), texture.clone()));
                        let bytes = |image: &gtk::gdk::Texture| {
                            i64::from(image.width()) * i64::from(image.height()) * 4
                        };
                        let mut usage = queue
                            .ready
                            .iter()
                            .map(|(_, texture)| bytes(texture))
                            .sum::<i64>();
                        while usage > 48 * 1024 * 1024 {
                            let Some((_, old)) = queue.ready.pop_front() else {
                                break;
                            };
                            usage -= bytes(&old);
                        }
                    }
                    queue.pending.remove(&url).unwrap_or_default()
                });
                for request in pending {
                    if let Some(picture) = request.picture.upgrade() {
                        (request.loaded)(&picture, texture.as_ref().map(|(image, _)| image));
                    }
                }
                pump_screenshots();
            },
        );
    }
}

fn labeled_control(label: &str, control: &gtk::DropDown) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, 4);
    group.set_hexpand(true);
    group.append(&home_label(label, "heading"));
    control.update_property(&[gtk::accessible::Property::Label(label)]);
    group.append(control);
    group
}

fn worker() -> packlift::core::Result<Runner> {
    Runner::new(None, Arc::new(|_| {}))
}

fn background<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    glib::MainContext::default().spawn_local(async move {
        if let Ok(result) = gio::spawn_blocking(job).await {
            done(result);
        }
    });
}

#[cfg(test)]
#[test]
fn main_navigation_preserves_searches_in_both_directions() {
    crate::with_gtk_test(|| {
        let window = adw::ApplicationWindow::builder().build();
        let store = gtk::SearchEntry::new();
        let library = gtk::SearchEntry::new();
        let pages = main_pages(&store);
        pages.add_named(&library, Some("library"));
        navigate(&window, &pages, false);
        store.set_text("Firefox");
        navigate(&window, &pages, true);
        assert_eq!(window.widget_name(), "packlift-library");
        library.set_text("Editor");
        navigate(&window, &pages, false);
        assert_eq!(pages.visible_child_name().as_deref(), Some("store"));
        assert_eq!(store.text(), "Firefox");
        navigate(&window, &pages, true);
        assert_eq!(pages.visible_child_name().as_deref(), Some("library"));
        assert_eq!(library.text(), "Editor");
        assert_eq!(pages.transition_duration(), 230);
        window.close();
    });
}

fn update_app(reference: &str) -> CatalogApp {
    let id = crate::flatpak_reference_parts(reference)
        .map(|parts| parts.0)
        .unwrap_or_default();
    CatalogApp {
        id: id.into(),
        name: id.into(),
        summary: String::new(),
        reference: reference.into(),
        icon: None,
    }
}

pub(super) fn update_icon(reference: &str, origin: &str) -> gtk::Image {
    let mut app = update_app(reference);
    if origin == "flathub" || origin.is_empty() {
        app.icon = Some(CatalogIcon::Flathub(None));
    }
    catalog_icon(&app, 36)
}

pub(super) fn load_update_notes(item: &crate::operations_ui::UpdateItem, label: &gtk::Label) {
    let app = update_app(&item.reference);
    let origin = item.origin.clone();
    let target = item.target.clone();
    let destination = if item.scope == "--system" {
        Destination::System
    } else {
        Destination::User
    };
    label.set_text(tr("Loading release notes…"));
    let label = label.downgrade();
    background(
        move || {
            let runner = worker().ok()?;
            let remote = if origin == "flathub" {
                store::flathub_remote(destination)
            } else {
                store::remotes(&runner, destination)
                    .ok()?
                    .into_iter()
                    .find(|remote| remote.name == origin)?
            };
            let details = store::app_details(&runner, &remote, &app).ok()?;
            details
                .releases
                .into_iter()
                .find(|release| {
                    release.version.trim_start_matches('v') == target.trim_start_matches('v')
                        && !release.notes.trim().is_empty()
                })
                .map(|release| release.notes)
        },
        move |result| {
            if let Some(label) = label.upgrade() {
                label.set_text(
                    result
                        .as_deref()
                        .unwrap_or(tr("No release notes available for this version.")),
                );
            }
        },
    );
}
