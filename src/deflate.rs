//! Joins separately compressed pieces into one deflate stream.
//!
//! libarchive compresses on one thread only. Big files are therefore cut into pieces that are
//! compressed at the same time. The last block of every piece says that the stream ends there;
//! to find that block, the piece has to be read once more, but not unpacked.

use alloc::vec::Vec;

/// Indexed by the next 15 bits. Every entry holds a symbol and, in the lower four bits, the
/// length of its code.
type Table = [u16; 1 << 15];

pub struct Tables {
    lengths: Table,
    distances: Table,
    /// The lengths of the codes that a table is made of.
    code: [u8; 320],
}

#[inline(never)]
fn fill(table: &mut Table, lengths: &[u8]) {
    let mut count = [0u32; 16];
    for &length in lengths {
        count[length as usize & 15] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    for length in 1..16 {
        next[length] = (next[length - 1] + count[length - 1]) << 1;
    }
    table.fill(0);
    for (symbol, &length) in lengths.iter().enumerate() {
        let length = length as usize & 15;
        if length > 0 {
            let code = (next[length] as u16).reverse_bits() >> (16 - length);
            next[length] += 1;
            for entry in table.iter_mut().skip(code as usize).step_by(1 << length) {
                *entry = (symbol << 4 | length) as u16;
            }
        }
    }
}

/// The next bits, at least 57 of them.
#[inline(never)]
fn peek(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at / 8..)?.first_chunk()?;
    Some((u64::from_le_bytes(*bytes) >> (at % 8)) as usize)
}

/// Where the last block of the stream starts and where it ends, in bits.
#[inline(never)]
fn last_block(data: &[u8], tables: &mut Tables) -> Option<(usize, usize)> {
    let Tables {
        lengths,
        distances,
        code,
    } = tables;
    let peek = |at| peek(data, at);
    let mut at = 0;
    loop {
        let start = at;
        let head = peek(at)?;
        at += 3;
        match head >> 1 & 3 {
            0 => {
                at = at.next_multiple_of(8);
                at += 32 + (peek(at)? & 0xffff) * 8;
            }
            1 => {
                for (symbol, length) in code.iter_mut().enumerate() {
                    *length = match symbol {
                        0..144 | 280..288 => 8,
                        144..256 => 9,
                        256..280 => 7,
                        _ => 5,
                    };
                }
                fill(lengths, &code[..288]);
                fill(distances, &code[288..318]);
            }
            2 => {
                let literals = (head >> 3 & 31) + 257;
                let all = literals + (head >> 8 & 31) + 1;
                let count = (head >> 13 & 15) + 4;
                at += 14;
                const ORDER: [u8; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                code.fill(0);
                for &symbol in ORDER.iter().take(count) {
                    *code.get_mut(symbol as usize)? = (peek(at)? & 7) as u8;
                    at += 3;
                }
                fill(distances, &code[..19]);
                let mut done = 0;
                while done < all {
                    let bits = peek(at)?;
                    let entry = distances[bits & 0x7fff] as usize;
                    let bits = bits >> (entry & 15);
                    let (value, repeat, extra) = match entry >> 4 {
                        16 => (*code.get(done.checked_sub(1)?)?, (bits & 3) + 3, 2),
                        17 => (0, (bits & 7) + 3, 3),
                        18 => (0, (bits & 127) + 11, 7),
                        length => (length as u8, 1, 0),
                    };
                    at += (entry & 15) + extra;
                    code.get_mut(done..done + repeat)?.fill(value);
                    done += repeat;
                }
                fill(lengths, code.get(..literals)?);
                fill(distances, code.get(literals..all)?);
            }
            _ => return None,
        }
        if head >> 1 & 3 != 0 {
            loop {
                let bits = peek(at)?;
                let entry = lengths[bits & 0x7fff] as usize;
                if entry == 0 {
                    return None;
                }
                at += entry & 15;
                let symbol = entry >> 4;
                if symbol == 256 {
                    break;
                }
                if symbol > 256 {
                    let extra = match symbol - 257 {
                        0..8 | 28.. => 0,
                        length => length / 4 - 1,
                    };
                    let entry = distances[bits >> ((entry & 15) + extra) & 0x7fff] as usize;
                    at += extra + (entry & 15) + (entry >> 5).saturating_sub(1);
                }
            }
        }
        if head & 1 == 1 {
            return Some((start, at));
        }
    }
}

/// Makes a complete stream continuable: clears the mark on its last block and fills it up to a
/// whole byte. The stream has to be followed by eight more bytes, which are removed.
pub fn open_end(data: &mut Vec<u8>, tables: &mut Tables) -> Option<()> {
    let (start, end) = last_block(data, tables)?;
    let length = end.div_ceil(8);
    if length + 8 != data.len() {
        return None;
    }
    data.truncate(length);
    data[start / 8] &= !(1 << (start % 8));
    // An empty stored block: three bits, zeros up to the next byte, and its length twice.
    if length * 8 - end < 3 {
        data.push(0);
    }
    data.extend([0, 0, 0xff, 0xff]);
    Some(())
}

/// The CRC-32 of two pieces after each other, from the CRC-32 of each.
pub fn join_crc(first: u32, second: u32, second_length: u64) -> u32 {
    /// Multiplies two polynomials modulo that of CRC-32.
    fn multiply(a: u32, mut b: u32) -> u32 {
        let mut product = 0;
        for bit in (0..32).rev() {
            if a >> bit & 1 == 1 {
                product ^= b;
            }
            b = b >> 1 ^ (0xedb88320 & (b & 1).wrapping_neg());
        }
        product
    }
    let mut shift = first;
    let mut power = 1 << 23; // eight zero bits
    let mut length = second_length;
    while length > 0 {
        if length & 1 == 1 {
            shift = multiply(shift, power);
        }
        power = multiply(power, power);
        length >>= 1;
    }
    shift ^ second
}
