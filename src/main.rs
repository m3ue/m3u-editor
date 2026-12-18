use std::process::ExitCode;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    let app = app::configure().create();
    // The API docs read the route table, which handlers aren't given
    laravel_openapi::remember_routes(&app);
    app.run()
}
