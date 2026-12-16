#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    board_cli::run(std::env::args().skip(1)).await
}
