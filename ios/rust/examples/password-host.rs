//! An SSH host to try the app's first connection against, without a real account: on 127.0.0.1
//! only, where a Simulator reaches it. Prints where it is and its made-up password, and serves
//! until Ctrl-C. `swarmd` is missing there until you copy it into the home folder it prints.
//!
//! Usage: cargo run --example password-host -- <empty folder> [port]

#[path = "../tests/common/mod.rs"]
mod common;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let home = std::path::PathBuf::from(args.next().expect("a folder to use as the home"));
    let port = args.next().map_or(2223, |p| p.parse().expect("a port"));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let password: String = common::random()[..4].iter().map(|b| format!("{b:02x}")).collect();
    let host = common::Host { home: home.clone(), password: password.clone(), takes: common::Takes::Password };
    let port = host.serve(port).await;
    println!("{}@127.0.0.1 port {port}, password {password}, home {}", common::USER, home.display());
    std::future::pending::<()>().await
}
