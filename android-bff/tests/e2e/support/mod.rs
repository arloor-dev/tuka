use android_bff::app::router::create_router;
use android_bff::app::state::AppState;

pub fn e2e_app() -> axum::Router {
    create_router(AppState::test_default())
}
