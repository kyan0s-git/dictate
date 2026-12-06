//! Text normalisation helpers: filler-word view filter and a small inverse
//! text normaliser for spoken cardinal numbers (SPEC §5.6). The stored
//! transcript is always verbatim; these are view/export transforms.

const FILLERS: &[&str] = &["um", "uh", "erm", "er", "hmm", "mm", "uhm", "ah"];

pub fn is_filler(word: &str) -> bool {
    let w = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    FILLERS.contains(&w.as_str())
}

pub fn without_fillers(words: &[&str]) -> Vec<String> {
    words
        .iter()
        .filter(|w| !is_filler(w))
        .map(|w| (*w).to_string())
        .collect()
}

fn unit(w: &str) -> Option<u64> {
    Some(match w {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

fn scale(w: &str) -> Option<u64> {
    Some(match w {
        "hundred" => 100,
        "thousand" => 1_000,
        "million" => 1_000_000,
        "billion" => 1_000_000_000,
        _ => return None,
    })
}

/// Replace runs of English number words with digits, and "percent" after a
/// number with "%". Single small numbers ("one", "two") are left as words
/// unless followed by a scale or "percent", to avoid "one of them" → "1 of them".
pub fn inverse_normalize(text: &str) -> String {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        let mut total = 0u64;
        let mut current = 0u64;
        let mut j = i;
        let mut used_scale = false;
        let mut count = 0;
        while j < toks.len() {
            let raw = toks[j];
            let w = raw.trim_end_matches([',', '.', '?', '!']).to_lowercase();
            let w = w.as_str();
            if let Some(u) = unit(w) {
                current += u;
            } else if let Some(s) = scale(w) {
                if s == 100 {
                    current = current.max(1) * 100;
                } else {
                    total += current.max(1) * s;
                    current = 0;
                }
                used_scale = true;
            } else if w == "and"
                && count > 0
                && j + 1 < toks.len()
                && unit(&toks[j + 1].to_lowercase()).is_some()
            {
                // "one hundred and five"
            } else {
                break;
            }
            count += 1;
            let ended = raw.ends_with([',', '.', '?', '!']);
            j += 1;
            if ended {
                break;
            }
        }
        let value = total + current;
        let next_is_percent = toks
            .get(j)
            .map(|t| t.to_lowercase().starts_with("percent"))
            .unwrap_or(false);
        let worth = count > 1 || used_scale || next_is_percent || value >= 10;
        if count > 0 && worth {
            let trailing: String = toks[j - 1]
                .chars()
                .rev()
                .take_while(|c| matches!(c, ',' | '.' | '?' | '!'))
                .collect();
            if next_is_percent {
                let p = toks[j];
                let rest = p.trim_start_matches(|c: char| c.is_alphabetic());
                out.push(format!("{value}%{rest}"));
                j += 1;
            } else {
                out.push(format!("{value}{trailing}"));
            }
            i = j;
        } else {
            out.push(toks[i].to_string());
            i += 1;
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itn_cases() {
        assert_eq!(
            inverse_normalize("we sold twenty five units"),
            "we sold 25 units"
        );
        assert_eq!(
            inverse_normalize("about three hundred and five people."),
            "about 305 people."
        );
        assert_eq!(
            inverse_normalize("growth of twelve percent"),
            "growth of 12%"
        );
        assert_eq!(inverse_normalize("one of them"), "one of them");
        assert_eq!(inverse_normalize("two thousand twenty six"), "2026");
    }

    #[test]
    fn fillers() {
        assert!(is_filler("Um,"));
        assert_eq!(without_fillers(&["so", "uh", "yes"]), vec!["so", "yes"]);
    }
}
