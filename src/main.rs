fn main() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the tokio runtime");
    let local = tokio::task::LocalSet::new();
    let code = local.block_on(&runtime, ai_council::cli::main());
    std::process::exit(code);
}
