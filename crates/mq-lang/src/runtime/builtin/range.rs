use crate::Shared;
use crate::number::Number;
use crate::runtime::runtime_value::RuntimeValue;

use super::{Error, MAX_ALLOC_SIZE};

pub(super) fn generate_numeric_range(start: isize, end: isize, step: isize) -> Result<Vec<RuntimeValue>, Error> {
    if step == 0 {
        return Err(Error::Runtime("step for range must not be zero".to_string()));
    }

    let range_size = if (step > 0 && end >= start) || (step < 0 && end <= start) {
        let diff = (end as i128) - (start as i128);
        let step_i128 = step as i128;
        usize::try_from((diff / step_i128).abs() + 1).unwrap_or(usize::MAX)
    } else {
        0
    };

    if range_size > MAX_ALLOC_SIZE {
        return Err(Error::Runtime(format!(
            "range size {} exceeds maximum allowed size of {}",
            range_size, MAX_ALLOC_SIZE
        )));
    }

    let mut result = Vec::with_capacity(range_size);
    let mut current = start;

    if step > 0 {
        while current <= end {
            result.push(RuntimeValue::Number(current.into()));
            let Some(next) = current.checked_add(step) else {
                break;
            };
            current = next;
        }
    } else {
        while current >= end {
            result.push(RuntimeValue::Number(current.into()));
            let Some(next) = current.checked_add(step) else {
                break;
            };
            current = next;
        }
    }

    Ok(result)
}

/// Generates a range from finite numbers that cannot use the integer path.
pub(super) fn generate_float_range(start: f64, end: f64, step: f64) -> Result<Vec<RuntimeValue>, Error> {
    if step == 0.0 {
        return Err(Error::Runtime("step for range must not be zero".to_string()));
    }
    if (step > 0.0 && end < start) || (step < 0.0 && end > start) {
        return Ok(Vec::new());
    }

    let span = end - start;
    let steps = span / step;
    let nearest = steps.round();
    // Allow rounding at endpoint scale, but cap it at sqrt(epsilon) of a step
    // so large offsets don't make a substantial overshoot look aligned.
    let tolerance = (2.0 * f64::EPSILON * start.abs().max(end.abs())).min(f64::EPSILON.sqrt() * step.abs());
    // Compare distances so rounding at a large start cannot hide an overshoot.
    let aligned = nearest >= 1.0 && step.mul_add(nearest, -span).abs() <= tolerance;
    let last = if aligned { nearest } else { steps.floor() };
    let size = last + 1.0;
    let range_size = Number::from(size)
        .to_usize()
        .filter(|&size| size <= MAX_ALLOC_SIZE)
        .ok_or_else(|| {
            Error::Runtime(format!(
                "range size {size} exceeds maximum allowed size of {MAX_ALLOC_SIZE}"
            ))
        })?;

    Ok((0..range_size)
        .map(|i| {
            let value = if aligned && i == range_size - 1 {
                end
            } else {
                step.mul_add(Number::from(i).value(), start)
            };
            RuntimeValue::Number(value.into())
        })
        .collect())
}

pub(super) fn generate_char_range(
    start_char: char,
    end_char: char,
    step: Option<i32>,
) -> Result<Vec<RuntimeValue>, Error> {
    let step = step.unwrap_or(if start_char <= end_char { 1 } else { -1 });

    if step == 0 {
        return Err(Error::Runtime("step for range must not be zero".to_string()));
    }

    let range_size = if (step > 0 && end_char >= start_char) || (step < 0 && end_char <= start_char) {
        let diff = (end_char as i64) - (start_char as i64);
        let step_i64 = step as i64;
        usize::try_from((diff / step_i64).abs() + 1).unwrap_or(usize::MAX)
    } else {
        0
    };

    let mut result = Vec::with_capacity(range_size);
    let mut current = start_char as i32;
    let end = end_char as i32;

    if step > 0 {
        while current <= end {
            if let Some(ch) = u32::try_from(current).ok().and_then(char::from_u32) {
                result.push(RuntimeValue::String(Shared::new(ch.to_string())));
            }
            let Some(next) = current.checked_add(step) else {
                break;
            };
            current = next;
        }
    } else {
        while current >= end {
            if let Some(ch) = u32::try_from(current).ok().and_then(char::from_u32) {
                result.push(RuntimeValue::String(Shared::new(ch.to_string())));
            }
            let Some(next) = current.checked_add(step) else {
                break;
            };
            current = next;
        }
    }

    Ok(result)
}

fn multi_char_range_count(start: &[u8], end: &[u8]) -> Result<u128, Error> {
    let too_large = || Error::Runtime(format!("range size exceeds maximum allowed size of {}", MAX_ALLOC_SIZE));

    // A common prefix does not change the difference.
    let common = start.iter().zip(end).take_while(|(a, b)| a == b).count();
    let (start, end) = (&start[common..], &end[common..]);

    if start > end {
        return Ok(1);
    }
    if start.len() > 16 {
        return Err(too_large());
    }

    let value = |bytes: &[u8]| bytes.iter().fold(0u128, |acc, &b| (acc << 8) | b as u128);
    (value(end) - value(start)).checked_add(1).ok_or_else(too_large)
}

pub(super) fn generate_multi_char_range(start: &str, end: &str) -> Result<Vec<RuntimeValue>, Error> {
    if start.len() != end.len() {
        return Err(Error::Runtime(
            "String range requires strings of equal length".to_string(),
        ));
    }

    let start_bytes = start.as_bytes();
    let end_bytes = end.as_bytes();

    let count = multi_char_range_count(start_bytes, end_bytes)?;

    if count > MAX_ALLOC_SIZE as u128 {
        return Err(Error::Runtime(format!(
            "range size {} exceeds maximum allowed size of {}",
            count, MAX_ALLOC_SIZE
        )));
    }

    let mut result = Vec::with_capacity(count as usize);
    let mut current = start_bytes.to_vec();

    loop {
        if let Ok(s) = String::from_utf8(current.clone()) {
            result.push(RuntimeValue::String(s.into()));
        }

        if current.as_slice() == end_bytes {
            break;
        }

        let mut carry = true;
        for byte in current.iter_mut().rev() {
            if carry {
                if *byte < 255 {
                    *byte += 1;
                    carry = false;
                } else {
                    *byte = 0;
                }
            }
        }

        if carry || current.as_slice() > end_bytes {
            break;
        }
    }

    Ok(result)
}
