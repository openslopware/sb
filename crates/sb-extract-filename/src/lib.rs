//! File-name metadata extraction: BPM claimed by file and folder names (ADR-0012).

use std::path::Path;

use sb_core::{
    Basis, CancelToken, Cost, Facet, FacetKind, FacetValue, FileAnalyzer, ProviderInfo, Tempo,
};

/// The [`FileAnalyzer`] producing the `Tempo` facet a file's name claims.
///
/// Looks for a claim in the file stem, then in the parent directory's name. A claim is a number
/// directly next to the word `bpm` (any case, either order), joined by nothing, one space, `_` or
/// `-`, with no letter or digit glued to either outer end: `128bpm`, `128 BPM`, `BPM_128`,
/// `127.5-bpm`. The number has 2 or 3 integer digits and an optional decimal part. Claims outside
/// 40–300 BPM are skipped; the first remaining claim in the name wins.
#[derive(Copy, Clone, Debug, Default)]
pub struct FileNameTempo;

impl FileAnalyzer for FileNameTempo {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "filename".into(),
            version: "1".into(),
            produces: vec![FacetKind::Tempo],
            cost: Cost::Cheap,
        }
    }

    fn analyze(&self, path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        let stem = path.file_stem();
        let folder = path.parent().and_then(Path::file_name);
        let bpm = [stem, folder]
            .into_iter()
            .flatten()
            .find_map(|name| claimed_bpm(&name.to_string_lossy()));
        Ok(bpm
            .map(|bpm| {
                Facet::from(FacetValue::Tempo(Tempo {
                    bpm,
                    basis: Basis::Name,
                    map: None,
                }))
            })
            .into_iter()
            .collect())
    }
}

const MIN_BPM: f32 = 40.0;
const MAX_BPM: f32 = 300.0;
const JOINERS: [char; 3] = [' ', '_', '-'];

#[derive(Copy, Clone, Debug, PartialEq)]
enum Token<'a> {
    /// A maximal run of ASCII digits, optionally followed by `.` and more digits.
    Number { int_digits: usize, value: f32 },
    /// A maximal run of alphabetic characters.
    Word(&'a str),
    /// Any other single character.
    Sep(char),
}

fn tokenize(name: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let len = if c.is_ascii_digit() {
            let int_digits = digit_run(rest);
            let frac_digits = match rest[int_digits..].strip_prefix('.') {
                Some(after_dot) => match digit_run(after_dot) {
                    0 => 0,
                    n => n + 1,
                },
                None => 0,
            };
            let len = int_digits + frac_digits;
            let value = rest[..len].parse().unwrap_or(f32::NAN);
            tokens.push(Token::Number { int_digits, value });
            len
        } else if c.is_alphabetic() {
            let len = rest
                .find(|c: char| !c.is_alphabetic())
                .unwrap_or(rest.len());
            tokens.push(Token::Word(&rest[..len]));
            len
        } else {
            tokens.push(Token::Sep(c));
            c.len_utf8()
        };
        rest = &rest[len..];
    }
    tokens
}

fn digit_run(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

fn claimed_bpm(name: &str) -> Option<f32> {
    let tokens = tokenize(name);
    (0..tokens.len()).find_map(|start| claim_at(&tokens, start))
}

/// The BPM of a claim whose first token is `tokens[start]`, if one starts there.
fn claim_at(tokens: &[Token], start: usize) -> Option<f32> {
    let last = match tokens.get(start + 1)? {
        Token::Sep(c) if JOINERS.contains(c) => start + 2,
        _ => start + 1,
    };
    let (int_digits, bpm) = match (tokens[start], *tokens.get(last)?) {
        (Token::Number { int_digits, value }, Token::Word(word))
        | (Token::Word(word), Token::Number { int_digits, value })
            if word.eq_ignore_ascii_case("bpm") =>
        {
            (int_digits, value)
        }
        _ => return None,
    };
    let open_before = start == 0 || matches!(tokens[start - 1], Token::Sep(_));
    let open_after = tokens
        .get(last + 1)
        .is_none_or(|t| matches!(t, Token::Sep(_)));
    let plausible = (2..=3).contains(&int_digits) && (MIN_BPM..=MAX_BPM).contains(&bpm);
    (open_before && open_after && plausible).then_some(bpm)
}
