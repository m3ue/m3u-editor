use laravel::Application;
use laravel::foundation::ApplicationBuilder;

/// A queue worker only: the PHP editor owns the schema, routes, and UI.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
}
