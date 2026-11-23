use axum::{Router, handler::Handler, routing};
use serde::Serialize;

use super::AppState;

#[derive(Serialize)]
pub(super) struct Route {
    method: &'static str,
    path: String,
}

impl Route {
    pub(super) fn new(method: &'static str, path: &str) -> Self {
        Self {
            method,
            path: path.into(),
        }
    }
}

pub(super) struct Routes {
    router: Router<AppState>,
    pub(super) reference: Vec<Route>,
}

impl Routes {
    pub(super) fn new() -> Self {
        Self {
            router: Router::new(),
            reference: Vec::new(),
        }
    }

    pub(super) fn get<T: 'static>(
        mut self,
        path: &str,
        handler: impl Handler<T, AppState>,
    ) -> Self {
        self.router = self.router.route(path, routing::get(handler));
        self.reference.push(Route::new("GET", path));
        self
    }

    pub(super) fn post<T: 'static>(
        mut self,
        path: &str,
        handler: impl Handler<T, AppState>,
    ) -> Self {
        self.router = self.router.route(path, routing::post(handler));
        self.reference.push(Route::new("POST", path));
        self
    }

    pub(super) fn merge(mut self, other: Self) -> Self {
        self.router = self.router.merge(other.router);
        self.reference.extend(other.reference);
        self
    }

    pub(super) fn into_router(self) -> Router<AppState> {
        self.router
    }
}
