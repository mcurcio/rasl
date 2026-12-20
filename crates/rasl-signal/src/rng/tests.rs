//! Replays numpy's draws from `parity/fixtures/rng.json` (written by S1's
//! `tools/parity/rng_fixture.py` with the project's numpy) and checks every bit.

use super::*;
use base64::Engine;
use serde_json::Value;

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../parity/fixtures/rng.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("the RNG fixture")).expect("JSON")
}

fn bytes(array: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(array["data"].as_str().unwrap())
        .unwrap()
}

fn u32s(array: &Value) -> Vec<u32> {
    bytes(array)
        .chunks(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

fn u64s(array: &Value) -> Vec<u64> {
    bytes(array)
        .chunks(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

fn ints(array: &Value) -> Vec<i64> {
    match array["dtype"].as_str().unwrap() {
        "int64" => bytes(array)
            .chunks(8)
            .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
            .collect(),
        "int32" => bytes(array)
            .chunks(4)
            .map(|c| i64::from(i32::from_le_bytes(c.try_into().unwrap())))
            .collect(),
        other => panic!("integer dtype {other}"),
    }
}

/// A decimal seed of any size as numpy's 32-bit words, least significant first.
fn seed_words(value: &Value) -> Vec<u32> {
    let mut digits: Vec<u32> = value
        .as_str()
        .unwrap()
        .bytes()
        .map(|b| u32::from(b - b'0'))
        .collect();
    let mut words = Vec::new();
    while !(digits.is_empty() || digits.iter().all(|&d| d == 0)) {
        // Divide the decimal digits by 2^32, keeping the remainder.
        let mut rem: u64 = 0;
        let mut quotient = Vec::with_capacity(digits.len());
        for d in &digits {
            let cur = rem * 10 + u64::from(*d);
            quotient.push((cur >> 32) as u32);
            rem = cur & 0xffff_ffff;
        }
        words.push(rem as u32);
        let first = quotient
            .iter()
            .position(|&d| d != 0)
            .unwrap_or(quotient.len());
        digits = quotient[first..].to_vec();
    }
    if words.is_empty() {
        words.push(0);
    }
    words
}

fn generator(value: &Value) -> (String, Generator) {
    let seq = SeedSequence::from_words(&seed_words(value));
    (
        value.as_str().unwrap().to_string(),
        Generator::from_bits(Pcg64::from_seed_sequence(&seq)),
    )
}

fn count(arg: &Value) -> usize {
    match arg {
        Value::Number(n) => n.as_u64().unwrap() as usize,
        Value::String(s) => s.parse().unwrap(),
        other => panic!("count {other}"),
    }
}

/// `arange(a, b, dtype=intp)` or `arange(n, dtype=intp)` as written in the fixture.
fn arange(text: &str) -> Vec<i64> {
    let inner = text
        .strip_prefix("arange(")
        .unwrap()
        .split(", dtype")
        .next()
        .unwrap();
    let bounds: Vec<i64> = inner.split(", ").map(|s| s.parse().unwrap()).collect();
    match bounds[..] {
        [n] => (0..n).collect(),
        [a, b] => (a..b).collect(),
        _ => panic!("arange {text}"),
    }
}

#[test]
fn seed_sequence_matches_numpy() {
    let fixture = fixture();
    for case in fixture["seed_sequence"].as_array().unwrap() {
        let s = case["seed"].as_str().unwrap();
        let seq = SeedSequence::from_words(&seed_words(&case["seed"]));
        assert_eq!(seq.pool().to_vec(), u32s(&case["pool"]), "pool, seed {s}");
        assert_eq!(
            seq.generate_state_u64(4),
            u64s(&case["generate_state_u64x4"]),
            "state, seed {s}"
        );
        let rng = Pcg64::from_seed_sequence(&seq);
        let (state, inc) = rng.state();
        assert_eq!(
            state.to_string(),
            case["pcg64_state"].as_str().unwrap(),
            "pcg64 state, seed {s}"
        );
        assert_eq!(
            inc.to_string(),
            case["pcg64_inc"].as_str().unwrap(),
            "pcg64 inc, seed {s}"
        );
    }
}

#[test]
fn generator_scripts_match_numpy() {
    let fixture = fixture();
    let scripts = fixture["scripts"].as_array().unwrap();
    assert!(!scripts.is_empty());
    for script in scripts {
        let (s, mut rng) = generator(&script["seed"]);
        for (k, call) in script["calls"].as_array().unwrap().iter().enumerate() {
            let args = &call["args"];
            let result = &call["result"];
            let what = format!(
                "seed {s}, {}, call {k} {} {args}",
                script["constructor"], call["method"]
            );
            match call["method"].as_str().unwrap() {
                "random_raw" => {
                    let n = count(&args["size"]);
                    let got: Vec<u64> = (0..n).map(|_| rng.bit_generator().next_u64()).collect();
                    assert_eq!(got, u64s(result), "{what}");
                }
                "random" => {
                    let n = count(&args["size"]);
                    match args["dtype"].as_str().unwrap() {
                        "float64" => {
                            let got: Vec<u64> =
                                rng.random_f64_n(n).iter().map(|v| v.to_bits()).collect();
                            assert_eq!(got, u64s(result), "{what}");
                        }
                        "float32" => {
                            let got: Vec<u32> =
                                rng.random_f32_n(n).iter().map(|v| v.to_bits()).collect();
                            assert_eq!(got, u32s(result), "{what}");
                        }
                        other => panic!("dtype {other}"),
                    }
                }
                "integers" => {
                    let low = args["low"].as_i64().unwrap();
                    let high: i64 = count(&args["high"]) as i64;
                    let n = count(&args["size"]);
                    assert_eq!(rng.integers(low, high, n).unwrap(), ints(result), "{what}");
                }
                "permutation" => {
                    let got = match &args["x"] {
                        Value::String(text) => rng.permutation_of(&arange(text)),
                        n => rng.permutation(count(n)),
                    };
                    assert_eq!(got, ints(result), "{what}");
                }
                "choice" => {
                    let values = arange(args["a"].as_str().unwrap());
                    let got = rng.choice(&values, count(&args["size"])).unwrap();
                    assert_eq!(got, ints(result), "{what}");
                }
                other => panic!("method {other}"),
            }
        }
    }
}

#[test]
fn what_numpy_refuses_is_an_error_not_a_panic() {
    let mut rng = Generator::new(42);
    assert_eq!(rng.integers(0, 0, 1).unwrap_err().0, "high <= low");
    let error = rng.choice(&[1, 2], 3).unwrap_err();
    assert_eq!(
        error.0,
        "Cannot take a larger sample than population when replace is False"
    );
    assert_eq!(rng.choice_indices(0, 0).unwrap(), Vec::<i64>::new());
}
