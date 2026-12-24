use std::io::{self, BufRead};

const GRAPH: &str = concat!(
    "function_declaration|reply|(turn, lines)|if_statement|if_statement|",
    "lexical_declaration|for_statement|return_statement|",
    "call_expression:Number.isInteger|call_expression:Number.isInteger|",
    "assignment_expression:parts[j]|template_substitution:turn|template_substitution:j|",
    "template_substitution:j * 13|call_expression:parts.join|",
    "call_expression:String(turn).padStart|call_expression:String"
);

fn bounded(bits: &str, max: f64) -> bool {
    let Ok(bits) = u64::from_str_radix(bits, 16) else {
        return false;
    };
    let n = f64::from_bits(bits);
    (0.0..=max).contains(&n) && n.fract() == 0.0
}

fn main() {
    let fields: Vec<_> = std::env::args().skip(1).collect();
    let checks = [
        ("disabled", "opt-in"),
        ("shape", GRAPH),
        (
            "source",
            "0db9ccee44ea99f90a2300a2a8bba1fedd1ad3a46b07363cb92e4e4d6987c421",
        ),
        (
            "engine",
            "39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f",
        ),
        (
            "libnode",
            "60cdfb2098094ea576bcf87f2e9afe0245b06f4f64ef7b46c8bc43eb6ffc67f6",
        ),
        ("abi", "v24.22.1/137/10/13.6.233.17-node.58"),
        (
            "artifact",
            "ece0c7702e107ef678a3e0a671448baa1dc38ffc1d7cfa4fc13c9f5b7ae01240",
        ),
    ];
    assert_eq!(fields.len(), checks.len());
    let refused = checks
        .iter()
        .zip(fields)
        .find_map(|(&(why, pin), value)| (value != pin).then_some(why));
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let args: Vec<_> = line.split(',').collect();
        let decision = match args.as_slice() {
            [turn, lines] if bounded(turn, 9999.) && bounded(lines, 1000.) => "native",
            _ => "domain",
        };
        println!("{}", refused.unwrap_or(decision));
    }
}
