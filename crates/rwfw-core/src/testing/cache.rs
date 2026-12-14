//! `app.cache()` and `app.limits()`: what the cache holds and whether a key is limited, on the
//! app's clock. See `docs/TESTING.md`.

use std::future::Future;
use std::panic::Location;

use crate::app::AppState;

use super::TestApp;

/// The cache of a [`TestApp`]: `app.cache()`. The keys are the app's (tenant `''`).
pub struct TestCache {
    state: AppState,
}

/// The rate limits of a [`TestApp`]: `app.limits()`.
pub struct TestLimits {
    state: AppState,
}

impl TestApp {
    /// The app's cache, to look at and clear. Panics when the router did not come from
    /// `RwfwApp::build`.
    #[track_caller]
    pub fn cache(&self) -> TestCache {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no cache: its router did not come from RwfwApp::build");
        };
        TestCache { state }
    }

    /// The app's rate limits, to assert and reset. Panics when the router did not come from
    /// `RwfwApp::build`.
    #[track_caller]
    pub fn limits(&self) -> TestLimits {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no limits: its router did not come from RwfwApp::build");
        };
        TestLimits { state }
    }
}

impl TestCache {
    /// The JSON stored at `key`, if it is fresh.
    pub async fn get_raw(&self, key: &str) -> Option<serde_json::Value> {
        self.state.cache.get_raw(key).await
    }

    /// Fails unless `key` holds a fresh value.
    #[track_caller]
    pub fn assert_cached<'a>(&'a self, key: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if self.get_raw(key).await.is_none() {
                panic!("{caller}: the cache has no fresh value at `{key}`");
            }
        }
    }

    /// Fails if `key` holds a fresh value.
    #[track_caller]
    pub fn assert_not_cached<'a>(&'a self, key: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if let Some(value) = self.get_raw(key).await {
                panic!("{caller}: the cache holds `{key}`: {value}");
            }
        }
    }

    /// Empty the cache: the table, the memory and `local()`.
    pub async fn clear(&self) {
        self.state.cache.clear_memory();
        crate::cache::clear_table(&self.state.db, None, None)
            .await
            .unwrap_or_else(|error| panic!("clearing rwfw_cache: {error}"));
    }
}

impl TestLimits {
    /// Fails unless a hit of `key` on the limit `name` would be refused now.
    #[track_caller]
    pub fn assert_limited<'a>(
        &'a self,
        name: &'a str,
        key: &'a str,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if self.state.limits.rate(name).check(key).await.is_ok() {
                panic!("{caller}: rate limit `{name}` lets `{key}` through");
            }
        }
    }

    /// Fails if a hit of `key` on the limit `name` would be refused now.
    #[track_caller]
    pub fn assert_not_limited<'a>(
        &'a self,
        name: &'a str,
        key: &'a str,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if let Err(limited) = self.state.limits.rate(name).check(key).await {
                panic!("{caller}: {limited}");
            }
        }
    }

    /// Forget every key of every limit: the table and this instance's memory.
    pub async fn reset_all(&self) {
        self.state.limits.clear_memory();
        crate::limits::delete_all(&self.state.db)
            .await
            .unwrap_or_else(|error| panic!("clearing rwfw_rate_limits: {error}"));
    }
}
