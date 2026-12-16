//! Embed a local API server without the CLI or a browser.
use board_server::{Options, serve};
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut config = Options {
        inspect: false,
        ..Options::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "serve" | "--no-inspect" => (),
            "--dir" => config.dir = args.next().expect("data directory").into(),
            "--port" => config.port = args.next().expect("port").parse()?,
            "--memory" => config.memory = true,
            "--database-url" => config.database_url = args.next(),
            flag => anyhow::bail!("unknown option {flag}"),
        }
    }
    serve(config).await
}
