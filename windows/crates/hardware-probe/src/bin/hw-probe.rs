// hw-probe — standalone diagnostic CLI for developers and test.
// The recorder app calls hwprobe::probe() in-process; it never spawns
// this binary at runtime.
//
// Usage:
//   hw-probe                full probe + deep encode benchmark
//   hw-probe --no-bench     quick capability probe only
//   hw-probe --out FILE     also write report to FILE (raw artifact)

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let deep = !args.iter().any(|a| a == "--no-bench");
    let out = args
        .windows(2)
        .find(|w| w[0] == "--out")
        .map(|w| w[1].clone());

    let r = hwprobe::probe(deep);
    let text = hwprobe::report_text(&r);
    print!("{text}");
    if let Some(path) = out {
        if let Err(e) = std::fs::write(&path, &text) {
            eprintln!("write {path}: {e}");
            std::process::exit(1);
        }
        println!("saved -> {path}");
    }
}
