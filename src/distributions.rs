//! Searchable desktop entries from the same releases as our Toolbx images.
//! tools/catalog.py generates this index. It contains no download URLs or commands.
use crate::store::{CatalogApp, CatalogPage, Destination, Remote};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distribution {
    Fedora,
    Ubuntu,
}

impl Distribution {
    pub fn family(self) -> &'static str {
        match self {
            Self::Fedora => "fedora",
            Self::Ubuntu => "ubuntu",
        }
    }

    pub fn remote(self) -> Remote {
        let (title, url) = match self {
            Self::Fedora => ("Fedora 43 · RPM", "https://packages.fedoraproject.org/"),
            Self::Ubuntu => ("Ubuntu 24.04 · DEB", "https://packages.ubuntu.com/noble/"),
        };
        Remote {
            name: String::new(),
            title: title.into(),
            url: url.into(),
            destination: Destination::User,
            flathub: false,
            distribution: Some(self),
        }
    }

    pub fn search(self, query: &str, page: usize, size: usize) -> CatalogPage {
        let query = query.trim().to_lowercase();
        let mut hits = INDEX
            .iter()
            .filter(|app| app.distro == self && app.search.contains(&query))
            .collect::<Vec<_>>();
        hits.sort_by_key(|app| {
            (
                !app.package.eq_ignore_ascii_case(&query),
                !app.search.starts_with(&query),
                app.name,
            )
        });
        let start = page.saturating_sub(1).saturating_mul(size);
        CatalogPage {
            has_next: hits.len() > start.saturating_add(size),
            apps: hits
                .into_iter()
                .skip(start)
                .take(size)
                .map(Entry::app)
                .collect(),
        }
    }

    pub fn resolve(self, id: &str, package: &str) -> Option<CatalogApp> {
        INDEX
            .iter()
            .find(|entry| {
                entry.distro == self
                    && entry.id.eq_ignore_ascii_case(id)
                    && entry.package == package
            })
            .map(Entry::app)
    }
}

struct Entry {
    distro: Distribution,
    id: &'static str,
    name: &'static str,
    package: &'static str,
    search: String,
}

impl Entry {
    fn app(&self) -> CatalogApp {
        CatalogApp {
            id: self.id.into(),
            name: self.name.into(),
            summary: format!("{} · {}", self.distro.remote().title, self.package),
            reference: self.package.into(),
            icon: None,
        }
    }
}

static INDEX: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    include_str!("../data/desktop-packages.tsv")
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let distro = match fields.next()? {
                "fedora" => Distribution::Fedora,
                "ubuntu" => Distribution::Ubuntu,
                _ => return None,
            };
            let (id, package, name) = (fields.next()?, fields.next()?, fields.next()?);
            Some(Entry {
                distro,
                id,
                package,
                name,
                search: format!("{name} {package} {id}").to_lowercase(),
            })
        })
        .collect()
});

pub fn choices(id: &str) -> Vec<(Remote, CatalogApp)> {
    INDEX
        .iter()
        .filter(|app| app.id.eq_ignore_ascii_case(id.trim_end_matches(".desktop")))
        .map(|app| (app.distro.remote(), app.app()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn official_catalogs_share_stable_ids_and_constrain_package_names() {
        assert_eq!(
            INDEX.len(),
            include_str!("../data/desktop-packages.tsv").lines().count()
        );
        for distro in [Distribution::Fedora, Distribution::Ubuntu] {
            let hit = distro.search("vlc", 1, 24).apps.remove(0);
            assert_eq!(hit.id, "org.videolan.VLC");
            assert_eq!(hit.reference, "vlc");
            assert!(distro.resolve(&hit.id, "--config=other").is_none());
            assert!(distro.resolve(&hit.id, "bash").is_none());
        }
        assert_eq!(choices("org.gnome.Calculator.desktop").len(), 2);
        assert_eq!(choices("org.blender.Blender").len(), 2);
    }
}
