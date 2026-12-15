//! Cauchy Reed-Solomon FEC over GF(2^8), as used by the PS5 remote stream.
//!
//! The console protects each video frame with `m` parity units. A receiver can
//! recover up to `m` missing units by treating them as erasures. This is a
//! Same code family as chiaki-ng's `fec.c`.

use std::fmt;

/// FEC failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FecError {
    /// The parameters or buffer are unusable.
    InvalidParameters,
    /// The buffer is smaller than `stride * (k + m)`.
    BufferTooSmall,
    /// More erasures were requested than parity units exist.
    TooManyErasures,
    /// Too few surviving units remain to invert the matrix.
    NotEnoughUnits,
    /// The Cauchy matrix is singular.
    SingularMatrix,
}

impl fmt::Display for FecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::InvalidParameters => "invalid FEC parameters",
            Self::BufferTooSmall => "FEC buffer is too small",
            Self::TooManyErasures => "more erasures than parity units",
            Self::NotEnoughUnits => "not enough units to recover",
            Self::SingularMatrix => "FEC matrix is singular",
        };
        formatter.write_str(text)
    }
}

impl std::error::Error for FecError {}

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

impl GfTables {
    fn new() -> Self {
        let mut tables = Self {
            exp: [0; 512],
            log: [0; 256],
        };
        let mut value: u16 = 1;
        for index in 0..255 {
            tables.exp[index] = value as u8;
            tables.log[value as usize] = index as u8;
            value <<= 1;
            if value & 0x100 != 0 {
                value ^= 0x11d;
            }
        }
        for index in 255..512 {
            tables.exp[index] = tables.exp[index - 255];
        }
        tables
    }
}

fn tables() -> &'static GfTables {
    static TABLES: std::sync::OnceLock<GfTables> = std::sync::OnceLock::new();
    TABLES.get_or_init(GfTables::new)
}

fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let tables = tables();
    tables.exp[usize::from(tables.log[a as usize]) + usize::from(tables.log[b as usize])]
}

fn gf_inv(a: u8) -> u8 {
    let tables = tables();
    tables.exp[255 - usize::from(tables.log[a as usize])]
}

fn gf_div(a: u8, b: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    gf_mul(a, gf_inv(b))
}

fn cauchy_entry(j: usize, column: usize, m: usize) -> u8 {
    gf_div(1, (j ^ (m + column)) as u8)
}

fn invert(matrix: &mut [u8], n: usize) -> bool {
    let mut inverse = vec![0_u8; n * n];
    for index in 0..n {
        inverse[index * n + index] = 1;
    }

    for column in 0..n {
        let mut pivot = column;
        while pivot < n && matrix[pivot * n + column] == 0 {
            pivot += 1;
        }
        if pivot == n {
            return false;
        }
        if pivot != column {
            for index in 0..n {
                matrix.swap(column * n + index, pivot * n + index);
                inverse.swap(column * n + index, pivot * n + index);
            }
        }

        let factor = gf_inv(matrix[column * n + column]);
        for index in 0..n {
            matrix[column * n + index] = gf_mul(matrix[column * n + index], factor);
            inverse[column * n + index] = gf_mul(inverse[column * n + index], factor);
        }

        for row in 0..n {
            if row == column {
                continue;
            }
            let value = matrix[row * n + column];
            if value == 0 {
                continue;
            }
            for index in 0..n {
                matrix[row * n + index] ^= gf_mul(value, matrix[column * n + index]);
                inverse[row * n + index] ^= gf_mul(value, inverse[column * n + index]);
            }
        }
    }

    matrix.copy_from_slice(&inverse);
    true
}

/// Builds the parity units for the first `k` source units in `buffer`.
///
/// Units are laid out at `stride` byte boundaries; only the first `unit_size`
/// bytes of each unit participate. Parity units start at index `k`.
pub fn encode(
    buffer: &mut [u8],
    unit_size: usize,
    stride: usize,
    k: usize,
    m: usize,
) -> Result<(), FecError> {
    if k == 0 || m == 0 || unit_size == 0 || stride < unit_size {
        return Err(FecError::InvalidParameters);
    }
    if buffer.len() < stride * (k + m) {
        return Err(FecError::BufferTooSmall);
    }

    for j in 0..m {
        let coding_offset = stride * (k + j);
        for byte in 0..unit_size {
            buffer[coding_offset + byte] = 0;
        }
        for column in 0..k {
            let coefficient = cauchy_entry(j, column, m);
            let source_offset = stride * column;
            for byte in 0..unit_size {
                buffer[coding_offset + byte] ^= gf_mul(coefficient, buffer[source_offset + byte]);
            }
        }
    }
    Ok(())
}

/// Reconstructs erased source units in `buffer` using the parity units.
///
/// Up to `m` erasures can be recovered. Recovered data is written back into
/// the source slots; the caller restores each unit's exact size from its first
/// two bytes.
pub fn decode(
    buffer: &mut [u8],
    unit_size: usize,
    stride: usize,
    k: usize,
    m: usize,
    erasures: &[usize],
) -> Result<(), FecError> {
    if k == 0 || m == 0 || unit_size == 0 || stride < unit_size {
        return Err(FecError::InvalidParameters);
    }
    if buffer.len() < stride * (k + m) {
        return Err(FecError::BufferTooSmall);
    }
    if erasures.len() > m {
        return Err(FecError::TooManyErasures);
    }

    let mut erased = vec![false; k + m];
    for &index in erasures {
        if index >= k + m {
            return Err(FecError::InvalidParameters);
        }
        erased[index] = true;
    }

    if !erased[..k].iter().any(|missing| *missing) {
        return Ok(());
    }

    let mut selected: Vec<usize> = (0..k + m).filter(|index| !erased[*index]).collect();
    if selected.len() < k {
        return Err(FecError::NotEnoughUnits);
    }
    selected.truncate(k);

    let mut matrix = vec![0_u8; k * k];
    for (row, &unit) in selected.iter().enumerate() {
        if unit < k {
            matrix[row * k + unit] = 1;
        } else {
            let j = unit - k;
            for column in 0..k {
                matrix[row * k + column] = cauchy_entry(j, column, m);
            }
        }
    }
    if !invert(&mut matrix, k) {
        return Err(FecError::SingularMatrix);
    }

    let mut recovered = vec![0_u8; k * unit_size];
    for byte in 0..unit_size {
        for row in 0..k {
            let mut value = 0;
            for (column, &unit) in selected.iter().enumerate() {
                value ^= gf_mul(matrix[row * k + column], buffer[unit * stride + byte]);
            }
            recovered[row * unit_size + byte] = value;
        }
    }

    for row in 0..k {
        if erased[row] {
            let target = row * stride;
            buffer[target..target + unit_size]
                .copy_from_slice(&recovered[row * unit_size..(row + 1) * unit_size]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(k: usize, m: usize, unit_size: usize, stride: usize) -> Vec<u8> {
        let mut buffer = vec![0_u8; stride * (k + m)];
        for unit in 0..k {
            for byte in 0..unit_size {
                buffer[unit * stride + byte] = (unit * 17 + byte * 3) as u8;
            }
        }
        buffer
    }

    #[test]
    fn recovers_one_missing_source_with_parity() {
        let (k, m, unit_size, stride) = (4, 2, 8, 16);
        let mut buffer = sample(k, m, unit_size, stride);
        encode(&mut buffer, unit_size, stride, k, m).expect("encode");
        let expected = buffer.clone();

        // Erase one source and one parity unit.
        for erased in [1, k] {
            buffer[erased * stride..(erased + 1) * stride].fill(0);
        }
        decode(&mut buffer, unit_size, stride, k, m, &[1, k]).expect("decode");

        for unit in 0..k {
            assert_eq!(
                &buffer[unit * stride..unit * stride + unit_size],
                &expected[unit * stride..unit * stride + unit_size]
            );
        }
    }

    #[test]
    fn recovers_every_source_from_parity_only() {
        let (k, m, unit_size, stride) = (3, 3, 5, 16);
        let mut buffer = sample(k, m, unit_size, stride);
        encode(&mut buffer, unit_size, stride, k, m).expect("encode");
        let expected = buffer.clone();

        for unit in 0..k {
            buffer[unit * stride..(unit + 1) * stride].fill(0);
        }
        decode(&mut buffer, unit_size, stride, k, m, &[0, 1, 2]).expect("decode");

        for unit in 0..k {
            assert_eq!(
                &buffer[unit * stride..unit * stride + unit_size],
                &expected[unit * stride..unit * stride + unit_size]
            );
        }
    }

    #[test]
    fn rejects_too_many_erasures() {
        let mut buffer = sample(3, 1, 4, 16);
        encode(&mut buffer, 4, 16, 3, 1).expect("encode");
        assert_eq!(
            decode(&mut buffer, 4, 16, 3, 1, &[0, 1]),
            Err(FecError::TooManyErasures)
        );
    }
}
