// Copyright (c) 2023 The BigDecimal-rs Contributors
//
// Permission is hereby granted, free of charge, to any
// person obtaining a copy of this software and associated
// documentation files (the "Software"), to deal in the
// Software without restriction, including without
// limitation the rights to use, copy, modify, merge,
// publish, distribute, sublicense, and/or sell copies of
// the Software, and to permit persons to whom the Software
// is furnished to do so, subject to the following
// conditions:
//
// The above copyright notice and this permission notice
// shall be included in all copies or substantial portions
// of the Software.

use af_sui_types::U256;

use super::IFixed;
use crate::I256;
use crate::types::onchain::max_i256;

const IFIXED_SCALE: i64 = 18;
const RADIX: u32 = 10;
const MAX_U256_DIGITS: usize = 78;

#[derive(thiserror::Error, Debug)]
#[error("Parsing string '{string}': {error}")]
pub struct Error {
    pub string: String,
    pub error: String,
}

pub(crate) fn ifixed_from_str(s: &str) -> Result<IFixed, Error> {
    convert(s).map_err(|error| Error {
        string: s.to_owned(),
        error,
    })
}

fn convert(s: &str) -> Result<IFixed, String> {
    let (base, exponent) = match s.split_once(['e', 'E']) {
        Some((base, exp)) => (
            base,
            exp.parse::<i128>()
                .map_err(|e| format!("Couldn't convert exponent to i128: {e:?}"))?,
        ),
        None => (s, 0),
    };
    if base.is_empty() {
        return Err("Missing base part of the number".into());
    }

    let (integer, fraction) = base.split_once('.').unwrap_or((base, ""));
    let decimal_offset = fraction.chars().filter(|&c| c != '_').count() as i128;
    let scale = decimal_offset
        .checked_sub(exponent)
        .and_then(|scale| i64::try_from(scale).ok())
        .ok_or_else(|| format!("Exponent overflow when parsing '{}'", s))?;

    // abs_diff also handles i64::MIN. A shift wider than usize exceeds
    // both the input length and the maximum amount of padding.
    let shift = usize::try_from(scale.abs_diff(IFIXED_SCALE)).unwrap_or(usize::MAX);
    // The two parts are disjoint slices of base. As before, truncate
    // bytes after removing the dot, then interpret the leading sign.
    let (integer, fraction) = (integer.as_bytes(), fraction.as_bytes());
    let digit_count = integer.len() + fraction.len();
    let (keep, padding) = if scale > IFIXED_SCALE {
        let Some(keep) = digit_count.checked_sub(shift) else {
            // Previously this underflowed. Only extend truncation to zero
            // for actual numbers, not arbitrary text with a tiny exponent.
            let mut magnitude = integer.iter().chain(fraction).copied().peekable();
            magnitude.next_if_eq(&b'-');
            if magnitude.peek().is_none() || !magnitude.all(|b| b.is_ascii_digit()) {
                return Err("Invalid decimal digits".into());
            }
            return Ok(IFixed::zero());
        };
        (keep, 0)
    } else {
        (digit_count, shift)
    };
    // Keep the first `keep` bytes of `integer ‖ fraction` without joining them.
    let (integer, fraction) = match integer.split_at_checked(keep) {
        // The kept bytes end inside the integer part: drop the whole fraction.
        Some((kept, _)) => (kept, &b""[..]),
        // The kept bytes reach into the fraction; `keep <= digit_count` keeps
        // this slice in bounds.
        None => (integer, &fraction[..keep - integer.len()]),
    };
    // A leading '-' of the kept bytes makes the number negative, as the old
    // `digits.starts_with('-')` did after truncation.
    let (is_neg, integer, mut fraction) = match (integer, fraction) {
        // The usual case: the integer part starts with the sign.
        ([b'-', rest @ ..], fraction) => (true, rest, fraction),
        // Empty integer part and the sign right after the dot, e.g. ".-5",
        // which 0.17.0 parses as -0.05.
        ([], [b'-', rest @ ..]) => (true, &b""[..], rest),
        // No leading sign. A '-' anywhere else stays in the digits and makes
        // `U256::from_str_radix` fail, as before.
        (integer, fraction) => (false, integer, fraction),
    };

    // Skip insignificant zeroes before enforcing the u256 digit budget.
    // The fixed buffer also bounds the work for any amount of padding.
    let integer = trim_leading_zeros(integer);
    if integer.is_empty() {
        fraction = trim_leading_zeros(fraction)
    };
    let len = integer.len() + fraction.len();
    if len > MAX_U256_DIGITS {
        return Err("Too many digits for u256".into());
    }
    if len == 0 {
        return Ok(IFixed::zero());
    }
    let mut buffer = [b'0'; MAX_U256_DIGITS];
    buffer[..integer.len()].copy_from_slice(integer);
    buffer[integer.len()..len].copy_from_slice(fraction);
    let padded = buffer
        .get(..len.saturating_add(padding))
        .ok_or("Too many digits for u256")?;
    // Truncation can split a non-ASCII character in malformed input.
    let u256_str = std::str::from_utf8(padded).map_err(|_| "Invalid decimal digits")?;
    let inner =
        U256::from_str_radix(u256_str, RADIX).map_err(|e| format!("Parsing inner u256: {e:?}"))?;

    if inner > max_i256() {
        return Err(format!("Inner digits exceed maximum '{}'", max_i256()));
    }

    let unsigned = IFixed::from_inner(I256::from_inner(inner));
    Ok(if is_neg { -unsigned } else { unsigned })
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let start = digits
        .iter()
        .position(|&b| b != b'0')
        .unwrap_or(digits.len());
    &digits[start..]
}

#[cfg(test)]
mod tests {
    use bigdecimal::BigDecimal;

    use super::*;
    use crate::types::Fixed;

    #[test]
    fn padding_is_bounded_before_expansion() {
        for input in [
            "1e1000000000000",
            "1e1000000000",
            "-1.5E+1000000000",
            "1e4294967296", // The old parser wrapped the padding on 32-bit targets and returned 1.
            "1e9223372036854775807",
            "1e9223372036854775808", // scale is i64::MIN
            "1e9223372036854775809",
            "1e-9223372036854775808",
            "1e170141183460469231731687303715884105727",
            "1e-170141183460469231731687303715884105728",
            "1e170141183460469231731687303715884105728",
        ] {
            assert!(input.parse::<IFixed>().is_err(), "{input}");
            assert!(input.parse::<Fixed>().is_err(), "{input}");
        }
        assert!(ifixed_from_str("5e58").is_ok());
        assert!(ifixed_from_str("6e58").is_err()); // 77 digits, outside signed range
        assert!(ifixed_from_str("1e59").is_err()); // 78 digits, fits u256 but not i256
        assert!(ifixed_from_str("1e60").is_err()); // 79 digits
        assert_eq!(
            ifixed_from_str(&format!("-{}5e58", "0".repeat(100))).unwrap(),
            ifixed_from_str("-5e58").unwrap()
        );
        assert_eq!(ifixed_from_str("-0.00e1000000000").unwrap(), IFixed::zero());
    }

    #[test]
    fn truncation_toward_zero_matches_plain_decimals() {
        let tiny = ifixed_from_str("0.0000000000000000001").unwrap();
        assert_eq!(tiny, IFixed::zero());
        for input in [
            "1e-19",
            "1e-100",
            "1.5e-100",
            "-1e-100",
            "-.5e-18",
            "1.e-19",
            "1e-4294967314", // The old parser wrapped the shift on 32-bit targets and returned 1e-18.
            "1e-9223372036854775807",
        ] {
            assert_eq!(ifixed_from_str(input).unwrap(), tiny, "{input}");
        }
        for input in ["1e-18", "19e-19", ".19E-17", "0.0000000000000000019"] {
            assert_eq!(ifixed_from_str(input).unwrap().into_inner(), I256::from(1));
            assert_eq!(
                ifixed_from_str(&format!("-{input}")).unwrap().into_inner(),
                I256::from(-1)
            );
        }
    }

    impl IFixed {
        fn from_f64_faulty(value: f64) -> Self {
            let max_i256 = U256::max_value() >> 1;
            let unsigned_inner = Fixed::from(value.abs()).into_inner().min(max_i256);
            let unsigned_inner = I256::from_inner(unsigned_inner);
            Self::from_inner(if value.is_sign_negative() {
                -unsigned_inner
            } else {
                unsigned_inner
            })
        }
    }

    #[test]
    fn original_conversion() {
        let mut float = 0.001_f64;
        let ifixed = IFixed::from_f64_faulty(float);
        insta::assert_snapshot!(ifixed, @"0.001");

        float = 0.009;
        let ifixed = IFixed::from_f64_faulty(float);
        insta::assert_snapshot!(ifixed, @"0.008999999999999999");

        float = 0.003;
        let ifixed = IFixed::from_f64_faulty(float);
        insta::assert_snapshot!(ifixed, @"0.003");

        float = 1e-18;
        let ifixed = IFixed::from_f64_faulty(float);
        insta::assert_snapshot!(ifixed, @"0.000000000000000001");

        float = 2.2238;
        let ifixed = IFixed::from_f64_faulty(float);
        insta::assert_snapshot!(ifixed, @"2.223800000000000256");
    }

    fn ifixed_from_f64(v: f64) -> std::result::Result<IFixed, super::Error> {
        ifixed_from_str(&v.to_string())
    }

    #[test]
    fn new_conversion() {
        let mut float = 0.001_f64;
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.001");

        float = 0.009;
        insta::assert_snapshot!(float, @"0.009");

        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.009");

        float = 0.003;
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.003");

        float = 1e-18;
        insta::assert_snapshot!(float, @"0.000000000000000001");
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.000000000000000001");

        float = 2.2238;
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"2.2238");

        float = 2.3e+10;
        insta::assert_snapshot!(float, @"23000000000");
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"23000000000.0");

        float = 1.234567e+20;
        insta::assert_snapshot!(float, @"123456700000000000000");
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"123456700000000000000.0");

        let ifixed = ifixed_from_str("2.3e+10").unwrap();
        insta::assert_snapshot!(ifixed, @"23000000000.0");

        let ifixed = ifixed_from_str("1.234567e+20").unwrap();
        insta::assert_snapshot!(ifixed, @"123456700000000000000.0");

        float = -2.2238;
        let ifixed = ifixed_from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"-2.2238");

        let ifixed = ifixed_from_str("-1.234567e+20").unwrap();
        insta::assert_snapshot!(ifixed, @"-123456700000000000000.0");

        let ifixed = ifixed_from_str(
            "57896044618658097711785492504343953926634992332820282019728.792003956564819967",
        )
        .unwrap();
        insta::assert_snapshot!(ifixed, @"57896044618658097711785492504343953926634992332820282019728.792003956564819967");

        let ifixed = ifixed_from_str(
            "-57896044618658097711785492504343953926634992332820282019728.792003956564819967",
        )
        .unwrap();
        insta::assert_snapshot!(ifixed, @"-57896044618658097711785492504343953926634992332820282019728.792003956564819967");

        let err = ifixed_from_str(
            "57896044618658097711785492504343953926634992332820282019728.792003956564819968",
        )
        .unwrap_err();
        insta::assert_debug_snapshot!(err, @r###"
        Error {
            string: "57896044618658097711785492504343953926634992332820282019728.792003956564819968",
            error: "Inner digits exceed maximum '57896044618658097711785492504343953926634992332820282019728792003956564819967'",
        }
        "###);

        float = f64::INFINITY;
        let err = ifixed_from_f64(float).unwrap_err();
        insta::assert_debug_snapshot!(err, @r###"
        Error {
            string: "inf",
            error: "Parsing inner u256: U256FromStrError(FromStrRadixErr { kind: InvalidCharacter, source: Some(Dec(InvalidCharacter)) })",
        }
        "###);

        float = f64::NEG_INFINITY;
        let err = ifixed_from_f64(float).unwrap_err();
        insta::assert_debug_snapshot!(err, @r###"
        Error {
            string: "-inf",
            error: "Parsing inner u256: U256FromStrError(FromStrRadixErr { kind: InvalidCharacter, source: Some(Dec(InvalidCharacter)) })",
        }
        "###);

        float = f64::NAN;
        let err = ifixed_from_f64(float).unwrap_err();
        insta::assert_debug_snapshot!(err, @r###"
        Error {
            string: "NaN",
            error: "Parsing inner u256: U256FromStrError(FromStrRadixErr { kind: InvalidCharacter, source: Some(Dec(InvalidCharacter)) })",
        }
        "###);
    }

    //==============================================================================================
    // Previous attempt at a 'lossless' conversion
    //==============================================================================================

    #[test]
    fn conversion_via_bigdecimal() {
        let mut float = 0.001_f64;
        let ifixed = IFixed::from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.001");

        float = 0.009;
        insta::assert_snapshot!(float, @"0.009");

        let ifixed = IFixed::from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.009");

        float = 0.003;
        let ifixed = IFixed::from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.003");

        float = 1e-18;
        let ifixed = IFixed::from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"0.000000000000000001");

        float = 2.2238;
        let ifixed = IFixed::from_f64(float).unwrap();
        insta::assert_snapshot!(ifixed, @"2.2238");
    }

    /// Demonstrating why the documentation recommends against converting from f64 directly.
    ///
    /// > It is not recommended to convert a floating point number to a decimal directly, as the
    /// > floating point representation may be unexpected
    #[test]
    fn bigdecimal_native_conversion() {
        let float = 0.009;
        insta::assert_snapshot!(float, @"0.009");

        let bigd: BigDecimal = "0.009".parse().unwrap();
        insta::assert_snapshot!(bigd, @"0.009");

        let bigd: BigDecimal = float.try_into().unwrap();
        insta::assert_snapshot!(bigd, @"0.00899999999999999931998839741709161899052560329437255859375");

        let bigd: BigDecimal = float.to_string().parse().unwrap();
        insta::assert_snapshot!(bigd, @"0.009");

        let float = 2.2238;
        insta::assert_snapshot!(float, @"2.2238");

        let bigd: BigDecimal = "2.2238".parse().unwrap();
        insta::assert_snapshot!(bigd, @"2.2238");

        let bigd: BigDecimal = float.try_into().unwrap();
        insta::assert_snapshot!(bigd, @"2.223800000000000220978790821391157805919647216796875");

        let bigd: BigDecimal = float.to_string().parse().unwrap();
        insta::assert_snapshot!(bigd, @"2.2238");
    }

    type Result<T> = std::result::Result<T, Error>;

    #[derive(thiserror::Error, Debug)]
    #[non_exhaustive]
    enum Error {
        #[error("Couldn't convert from {value}: {error}")]
        FromF64 { value: f64, error: String },
    }

    trait FromF64: Sized {
        fn from_f64(value: f64) -> Result<Self>;
    }

    impl FromF64 for IFixed {
        fn from_f64(value: f64) -> Result<Self> {
            let decimal: BigDecimal = value.to_string().parse().map_err(|e| Error::FromF64 {
                value,
                error: format!("Parsing string representation: {e:?}"),
            })?;
            let bytes = decimal
                .with_scale(IFIXED_SCALE)
                .into_bigint_and_scale()
                .0
                .to_signed_bytes_le();
            let u256_bytes = get_bytes_padded(bytes).map_err(|vec| Error::FromF64 {
                value,
                error: format!("BigDecimal has too many bytes; {} > 32", vec.len()),
            })?;
            Ok(Self::from_inner(I256::from_inner(U256::from_le_bytes(
                &u256_bytes,
            ))))
        }
    }

    fn get_bytes_padded<const N: usize>(mut vec: Vec<u8>) -> std::result::Result<[u8; N], Vec<u8>> {
        if vec.len() > N {
            return Err(vec);
        }
        // Pad with zeros if len < N
        vec.resize(N, 0);
        Ok(vec.try_into().expect("len == N"))
    }
}
