fn main() {
    // Windows gives the first thread 1 MiB, which a debug build can exceed.
    let work = std::thread::Builder::new().stack_size(16 << 20).spawn(mvc::cli::main);
    std::process::exit(work.expect("a thread").join().unwrap_or(101))
}
