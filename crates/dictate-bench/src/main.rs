//! dictate-bench
//!   probe                         print hardware profile + tier
//!   wer <ref.txt> <hyp.txt>       word error rate
//!   der <ref.json> <hyp.json>     diarization error rate (turn lists as JSON)

use dictate_bench::{der, hardware, wer};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = match args.get(1).map(String::as_str) {
        Some("probe") => {
            let p = hardware::probe(false);
            serde_json::json!({ "profile": p, "tier": format!("{:?}", p.tier()) })
        }
        Some("wer") if args.len() == 4 => match (
            std::fs::read_to_string(&args[2]),
            std::fs::read_to_string(&args[3]),
        ) {
            (Ok(r), Ok(h)) => {
                let s = wer::score(&r, &h);
                serde_json::json!({ "wer": s.wer(), "stats": s })
            }
            _ => fail("could not read input files"),
        },
        Some("der") if args.len() == 4 => {
            let load = |p: &str| {
                std::fs::read_to_string(p)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Vec<dictate_align::SpeakerTurn>>(&s).ok())
            };
            match (load(&args[2]), load(&args[3])) {
                (Some(r), Some(h)) => {
                    let s = der::score(&r, &h, 10, 0);
                    serde_json::json!({ "der": s.der(), "stats": s })
                }
                _ => fail("could not read turn files"),
            }
        }
        _ => fail("usage: dictate-bench probe | wer <ref> <hyp> | der <ref.json> <hyp.json>"),
    };
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
}

fn fail(msg: &str) -> serde_json::Value {
    eprintln!("{msg}");
    std::process::exit(2);
}
