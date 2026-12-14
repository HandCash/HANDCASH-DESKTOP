// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Multi-tab embedded browser state store — 1:1 port of the embedded browser
//! slice in `src/wallet/navStore.ts`.
//!
//! Parked tabs stay mounted in `.wallet-nav-stage` keyed by `origin` so
//! responsive apps and Servo WebViews keep their viewport, scroll, and JS state
//! when the user switches wallet sections or opens a permission prompt.

/// One open in-app browser tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserTab {
    /// Canonical app origin (tab key).
    pub origin: String,
    /// Display name (app name or host).
    pub name: String,
    /// Initial URL the tab was created with (stable so navigating does not remount).
    pub entry_url: String,
    /// Live URL as the user navigates inside the tab.
    pub url: String,
    /// Deterministic `data-aeon-gpu-surface` identifier for `aeon-servo`.
    pub surface_id: String,
    /// Captured preview thumbnail data URL for `AppBrowserTabSwitcher`.
    pub preview_data_url: Option<String>,
}

/// Compute a stable, CSS/attribute-safe `data-aeon-gpu-surface` id for an origin.
pub fn surface_id_for_origin(origin: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in origin.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("hc-browser-{hash:016x}")
}

/// Embedded browser tab collection + active tab + tab switcher overlay state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserTabsStore {
    pub tabs: Vec<BrowserTab>,
    pub active_origin: Option<String>,
    pub tab_switcher_open: bool,
}

impl BrowserTabsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_tab(&self) -> Option<&BrowserTab> {
        if let Some(ref active) = self.active_origin {
            if let Some(tab) = self.tabs.iter().find(|t| t.origin == *active) {
                return Some(tab);
            }
        }
        self.tabs.first()
    }

    /// Open or focus a tab for `origin`. Matches `openEmbeddedAppBrowser` in `navStore.ts`.
    pub fn open_tab(&mut self, origin: String, name: String, url: String) -> BrowserTab {
        if let Some(existing) = self.tabs.iter_mut().find(|t| t.origin == origin) {
            if !url.trim().is_empty() {
                existing.url = url;
            }
            if !name.trim().is_empty() {
                existing.name = name;
            }
            let out = existing.clone();
            self.active_origin = Some(origin);
            self.tab_switcher_open = false;
            return out;
        }
        let surface_id = surface_id_for_origin(&origin);
        let tab = BrowserTab {
            origin: origin.clone(),
            name,
            entry_url: url.clone(),
            url,
            surface_id,
            preview_data_url: None,
        };
        self.tabs.push(tab.clone());
        self.active_origin = Some(origin);
        self.tab_switcher_open = false;
        tab
    }

    /// Remember the latest URL navigated to inside an existing tab without remounting it.
    pub fn note_url(&mut self, origin: &str, url: String) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.origin == origin) {
            if !url.trim().is_empty() {
                tab.url = url;
            }
        }
    }

    /// Focus a specific origin (or the current active / first tab if `None`).
    pub fn focus_tab(&mut self, origin: Option<&str>) -> Option<BrowserTab> {
        let target = match origin {
            Some(o) => self.tabs.iter().find(|t| t.origin == o),
            None => self.active_tab(),
        }
        .cloned()?;
        self.active_origin = Some(target.origin.clone());
        self.tab_switcher_open = false;
        Some(target)
    }

    /// Close `origin` and return the next active tab (neighbor) if any remain.
    pub fn close_tab(&mut self, origin: &str) -> Option<BrowserTab> {
        let Some(idx) = self.tabs.iter().position(|t| t.origin == origin) else {
            return self.active_tab().cloned();
        };
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.active_origin = None;
            self.tab_switcher_open = false;
            return None;
        }
        if self.active_origin.as_deref() == Some(origin) || self.active_origin.is_none() {
            let next_idx = idx.min(self.tabs.len() - 1);
            self.active_origin = Some(self.tabs[next_idx].origin.clone());
        }
        self.active_tab().cloned()
    }

    /// Store a captured preview data URL for `origin` (ignored if tab was closed).
    pub fn set_preview(&mut self, origin: &str, data_url: String) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.origin == origin) {
            if tab.preview_data_url.as_deref() != Some(data_url.as_str()) {
                tab.preview_data_url = Some(data_url);
            }
        }
    }

    pub fn set_tab_switcher_open(&mut self, open: bool) {
        self.tab_switcher_open = open && !self.tabs.is_empty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_upsert_note_url_and_close_match_ts_nav_store() {
        let mut store = BrowserTabsStore::new();
        assert_eq!(store.open_tab_count(), 0);
        assert!(store.active_tab().is_none());

        let t1 = store.open_tab(
            "https://market.handcash.io".into(),
            "Market".into(),
            "https://market.handcash.io/".into(),
        );
        assert_eq!(store.open_tab_count(), 1);
        assert_eq!(store.active_origin.as_deref(), Some("https://market.handcash.io"));
        assert!(t1.surface_id.starts_with("hc-browser-"));

        let _t2 = store.open_tab(
            "https://handcash.io".into(),
            "HandCash".into(),
            "https://handcash.io/".into(),
        );
        assert_eq!(store.open_tab_count(), 2);
        assert_eq!(store.active_origin.as_deref(), Some("https://handcash.io"));

        // Note URL updates live url without changing entry_url
        store.note_url("https://handcash.io", "https://handcash.io/docs".into());
        assert_eq!(store.active_tab().unwrap().entry_url, "https://handcash.io/");
        assert_eq!(store.active_tab().unwrap().url, "https://handcash.io/docs");

        // Upsert existing tab keeps count=2 and focuses it
        store.open_tab(
            "https://market.handcash.io".into(),
            "Market".into(),
            "https://market.handcash.io/items".into(),
        );
        assert_eq!(store.open_tab_count(), 2);
        assert_eq!(store.active_origin.as_deref(), Some("https://market.handcash.io"));

        // Preview stored and switcher toggled
        store.set_preview("https://market.handcash.io", "data:image/png;base64,AA==".into());
        store.set_tab_switcher_open(true);
        assert!(store.tab_switcher_open);

        // Closing active tab selects neighbor
        let next = store.close_tab("https://market.handcash.io");
        assert_eq!(next.as_ref().map(|t| t.origin.as_str()), Some("https://handcash.io"));
        assert_eq!(store.open_tab_count(), 1);

        // Closing last tab clears active_origin and switcher
        let none = store.close_tab("https://handcash.io");
        assert!(none.is_none());
        assert_eq!(store.open_tab_count(), 0);
        assert!(!store.tab_switcher_open);
    }
}
