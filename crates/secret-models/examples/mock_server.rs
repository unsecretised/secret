//! A pretend model server, for trying Secret without a real one:
//! `cargo run -p secret-models --example mock_server --features test-support`

use secret_models::testing::{KEY, MODELS, MockServer};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let server = MockServer::start().await;
    println!("Address: {}\nAPI key: {KEY}", server.url);
    println!("Models:  {}", MODELS.join(", "));
    std::future::pending::<()>().await;
}
