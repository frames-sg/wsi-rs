use encoding::{all, DecoderTrap, EncoderTrap, Encoding as _, EncodingRef};

use crate::error::invalid;
use crate::Error;

/// A supported DICOM Specific Character Set declaration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CharacterSet(Mode);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Default,
    Direct(Repertoire),
    Iso2022(Declaration),
    Utf8,
    Gbk,
    Gb18030,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Declaration {
    initial_g1: Option<Repertoire>,
    allowed: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Repertoire {
    Ir13,
    Ir87,
    Ir100,
    Ir101,
    Ir109,
    Ir110,
    Ir126,
    Ir127,
    Ir138,
    Ir144,
    Ir149,
    Ir166,
}

impl CharacterSet {
    /// Parses the encoded value of Specific Character Set (0008,0005).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if !bytes.is_ascii() {
            return Err(invalid("Specific Character Set is not ASCII"));
        }
        let declaration = std::str::from_utf8(bytes)
            .expect("ASCII is UTF-8")
            .trim_end_matches([' ', '\0']);
        let mut terms = declaration.split('\\');
        let first = terms.next().unwrap_or_default();
        let Some(second) = terms.next() else {
            return parse_single(first);
        };

        let initial_g1 = parse_value_one(first)?;
        let mut allowed = initial_g1.map_or(0, Repertoire::bit);
        for term in std::iter::once(second).chain(terms) {
            let repertoire = parse_extension(term)?;
            if allowed & repertoire.bit() != 0 {
                return Err(invalid(
                    "Specific Character Set repeats a character repertoire",
                ));
            }
            allowed |= repertoire.bit();
        }
        Ok(Self(Mode::Iso2022(Declaration {
            initial_g1,
            allowed,
        })))
    }

    /// Decodes a DICOM text value without replacement of malformed bytes.
    pub fn decode(&self, bytes: &[u8]) -> Result<String, Error> {
        match self.0 {
            Mode::Default => decode_default(bytes),
            Mode::Direct(repertoire) => decode_direct(repertoire, bytes),
            Mode::Iso2022(declaration) => decode_iso2022(declaration, bytes),
            Mode::Utf8 => decode_with(all::UTF_8, bytes),
            Mode::Gbk => decode_with(all::GBK, bytes),
            Mode::Gb18030 => decode_with(all::GB18030, bytes),
        }
    }

    /// Encodes canonical DICOM text, resetting code extensions at value and name delimiters.
    ///
    /// Unrepresentable characters are rejected rather than replaced.
    pub fn encode(&self, text: &str) -> Result<Vec<u8>, Error> {
        match self.0 {
            Mode::Default => encode_default(text),
            Mode::Direct(repertoire) => encode_direct(repertoire, text),
            Mode::Iso2022(declaration) => encode_iso2022(declaration, text),
            Mode::Utf8 => Ok(text.as_bytes().to_vec()),
            Mode::Gbk => encode_round_trip(all::GBK, text),
            Mode::Gb18030 => encode_round_trip(all::GB18030, text),
        }
    }
}

impl Repertoire {
    const ALL: [Self; 12] = [
        Self::Ir13,
        Self::Ir87,
        Self::Ir100,
        Self::Ir101,
        Self::Ir109,
        Self::Ir110,
        Self::Ir126,
        Self::Ir127,
        Self::Ir138,
        Self::Ir144,
        Self::Ir149,
        Self::Ir166,
    ];

    const fn bit(self) -> u16 {
        1 << self as u8
    }

    fn encoding(self) -> EncodingRef {
        match self {
            Self::Ir13 => all::WINDOWS_31J,
            Self::Ir87 => all::ISO_2022_JP,
            Self::Ir100 => all::ISO_8859_1,
            Self::Ir101 => all::ISO_8859_2,
            Self::Ir109 => all::ISO_8859_3,
            Self::Ir110 => all::ISO_8859_4,
            Self::Ir126 => all::ISO_8859_7,
            Self::Ir127 => all::ISO_8859_6,
            Self::Ir138 => all::ISO_8859_8,
            Self::Ir144 => all::ISO_8859_5,
            Self::Ir149 => all::WINDOWS_949,
            Self::Ir166 => all::WINDOWS_874,
        }
    }
}

fn parse_single(term: &str) -> Result<CharacterSet, Error> {
    let mode = match term {
        "" | "Default" | "ISO_IR 6" | "ISO_IR_6" | "ISO 2022 IR 6" => Mode::Default,
        "ISO_IR 13" | "ISO_IR_13" | "ISO 2022 IR 13" => Mode::Direct(Repertoire::Ir13),
        "ISO_IR 87" | "ISO_IR_87" | "ISO 2022 IR 87" => iso2022_only(Repertoire::Ir87),
        "ISO_IR 100" | "ISO_IR_100" | "ISO 2022 IR 100" => Mode::Direct(Repertoire::Ir100),
        "ISO_IR 101" | "ISO_IR_101" | "ISO 2022 IR 101" => Mode::Direct(Repertoire::Ir101),
        "ISO_IR 109" | "ISO_IR_109" | "ISO 2022 IR 109" => Mode::Direct(Repertoire::Ir109),
        "ISO_IR 110" | "ISO_IR_110" | "ISO 2022 IR 110" => Mode::Direct(Repertoire::Ir110),
        "ISO_IR 126" | "ISO_IR_126" | "ISO 2022 IR 126" => Mode::Direct(Repertoire::Ir126),
        "ISO_IR 127" | "ISO_IR_127" | "ISO 2022 IR 127" => Mode::Direct(Repertoire::Ir127),
        "ISO_IR 138" | "ISO_IR_138" | "ISO 2022 IR 138" => Mode::Direct(Repertoire::Ir138),
        "ISO_IR 144" | "ISO_IR_144" | "ISO 2022 IR 144" => Mode::Direct(Repertoire::Ir144),
        "ISO_IR 149" | "ISO_IR_149" => Mode::Direct(Repertoire::Ir149),
        "ISO 2022 IR 149" => iso2022_only(Repertoire::Ir149),
        "ISO_IR 166" | "ISO_IR_166" | "ISO 2022 IR 166" => Mode::Direct(Repertoire::Ir166),
        "ISO_IR 192" | "ISO_IR_192" => Mode::Utf8,
        "GBK" | "GB2312" | "ISO 2022 IR 58" => Mode::Gbk,
        "GB18030" => Mode::Gb18030,
        _ => return Err(invalid("unsupported Specific Character Set")),
    };
    Ok(CharacterSet(mode))
}

fn parse_value_one(term: &str) -> Result<Option<Repertoire>, Error> {
    // WHY: the first entry in a multi-valued declaration sets the initial single-byte repertoire.
    match parse_single(term)?.0 {
        Mode::Default => Ok(None),
        Mode::Direct(repertoire) if repertoire != Repertoire::Ir149 => Ok(Some(repertoire)),
        _ => Err(invalid("unsupported Value 1 of Specific Character Set")),
    }
}

fn parse_extension(term: &str) -> Result<Repertoire, Error> {
    match term {
        "ISO 2022 IR 87" => Ok(Repertoire::Ir87),
        "ISO 2022 IR 149" => Ok(Repertoire::Ir149),
        _ if term.starts_with("ISO 2022 IR ") => parse_value_one(term)?
            .ok_or_else(|| invalid("missing Specific Character Set extension")),
        _ => Err(invalid("unsupported Specific Character Set extension")),
    }
}

fn iso2022_only(repertoire: Repertoire) -> Mode {
    Mode::Iso2022(Declaration {
        initial_g1: None,
        allowed: repertoire.bit(),
    })
}

fn decode_default(bytes: &[u8]) -> Result<String, Error> {
    if bytes.is_ascii() {
        Ok(std::str::from_utf8(bytes)
            .expect("ASCII is UTF-8")
            .to_owned())
    } else {
        Err(invalid(
            "text is outside the DICOM default character repertoire",
        ))
    }
}

fn decode_direct(repertoire: Repertoire, bytes: &[u8]) -> Result<String, Error> {
    match repertoire {
        Repertoire::Ir13 => decode_ir13(bytes),
        Repertoire::Ir149 => decode_ir149(bytes),
        _ => decode_with(repertoire.encoding(), bytes),
    }
}

fn encode_default(text: &str) -> Result<Vec<u8>, Error> {
    if text.is_ascii() {
        Ok(text.as_bytes().to_vec())
    } else {
        Err(invalid(
            "text is outside the DICOM default character repertoire",
        ))
    }
}

fn encode_direct(repertoire: Repertoire, text: &str) -> Result<Vec<u8>, Error> {
    let encoded = encode_with(repertoire.encoding(), text)?;
    match repertoire {
        Repertoire::Ir13 if !valid_ir13(&encoded) => {
            Err(invalid("text contains characters outside ISO-IR 13"))
        }
        Repertoire::Ir149 if !valid_ir149(&encoded) => {
            Err(invalid("text contains characters outside ISO-IR 149"))
        }
        _ if decode_direct(repertoire, &encoded).is_ok_and(|decoded| decoded == text) => {
            Ok(encoded)
        }
        _ => Err(invalid("DICOM character set does not round-trip this text")),
    }
}

fn encode_iso2022(declaration: Declaration, text: &str) -> Result<Vec<u8>, Error> {
    let mut output = Vec::with_capacity(text.len());
    let mut g0 = None;
    let mut g1 = declaration.initial_g1;
    for character in text.chars() {
        if character.is_ascii() {
            let byte = character as u8;
            reset_g0(&mut output, &mut g0);
            if is_delimiter(byte) {
                restore_g1(&mut output, declaration.initial_g1, &mut g1)?;
                g1 = declaration.initial_g1;
            }
            output.push(byte);
            continue;
        }

        let (repertoire, encoded) = choose_repertoire(declaration, character)
            .ok_or_else(|| invalid("text is not representable by Specific Character Set"))?;
        if repertoire == Repertoire::Ir87 {
            if g0 != Some(Repertoire::Ir87) {
                output.extend_from_slice(b"\x1B$B");
                g0 = Some(Repertoire::Ir87);
            }
        } else {
            reset_g0(&mut output, &mut g0);
            if g1 != Some(repertoire) {
                write_g1_designation(&mut output, repertoire)?;
                g1 = Some(repertoire);
            }
        }
        output.extend_from_slice(&encoded);
    }
    reset_g0(&mut output, &mut g0);
    restore_g1(&mut output, declaration.initial_g1, &mut g1)?;
    Ok(output)
}

fn choose_repertoire(declaration: Declaration, character: char) -> Option<(Repertoire, Vec<u8>)> {
    if let Some(initial) = declaration.initial_g1 {
        if let Some(encoded) = try_encode_character(initial, character) {
            return Some((initial, encoded));
        }
    }
    for repertoire in Repertoire::ALL {
        if declaration.allowed & repertoire.bit() != 0 && Some(repertoire) != declaration.initial_g1
        {
            if let Some(encoded) = try_encode_character(repertoire, character) {
                return Some((repertoire, encoded));
            }
        }
    }
    None
}

fn try_encode_character(repertoire: Repertoire, character: char) -> Option<Vec<u8>> {
    let mut utf8 = [0; 4];
    let text: &str = character.encode_utf8(&mut utf8);
    if repertoire == Repertoire::Ir87 {
        let encoded = all::ISO_2022_JP.encode(text, EncoderTrap::Strict).ok()?;
        let encoded_pair = (encoded.len() == 5 && encoded.starts_with(b"\x1B$B"))
            || (encoded.len() == 8
                && encoded.starts_with(b"\x1B$B")
                && encoded.ends_with(b"\x1B(B"));
        return encoded_pair.then(|| encoded[3..5].to_vec());
    }
    let encoded = repertoire
        .encoding()
        .encode(text, EncoderTrap::Strict)
        .ok()?;
    let valid = match repertoire {
        Repertoire::Ir13 => valid_ir13(&encoded),
        Repertoire::Ir149 => valid_ir149(&encoded),
        Repertoire::Ir87 => false,
        _ => encoded.len() == 1,
    };
    (valid && decode_direct(repertoire, &encoded).is_ok_and(|decoded| decoded == text))
        .then_some(encoded)
}

fn reset_g0(output: &mut Vec<u8>, g0: &mut Option<Repertoire>) {
    if g0.take().is_some() {
        output.extend_from_slice(b"\x1B(B");
    }
}

fn restore_g1(
    output: &mut Vec<u8>,
    initial: Option<Repertoire>,
    current: &mut Option<Repertoire>,
) -> Result<(), Error> {
    if let Some(initial) = initial {
        if *current != Some(initial) {
            write_g1_designation(output, initial)?;
            *current = Some(initial);
        }
    }
    Ok(())
}

fn write_g1_designation(output: &mut Vec<u8>, repertoire: Repertoire) -> Result<(), Error> {
    let bytes: &[u8] = match repertoire {
        Repertoire::Ir13 => b"\x1B)I",
        Repertoire::Ir100 => b"\x1B-A",
        Repertoire::Ir101 => b"\x1B-B",
        Repertoire::Ir109 => b"\x1B-C",
        Repertoire::Ir110 => b"\x1B-D",
        Repertoire::Ir126 => b"\x1B-F",
        Repertoire::Ir127 => b"\x1B-G",
        Repertoire::Ir138 => b"\x1B-H",
        Repertoire::Ir144 => b"\x1B-L",
        Repertoire::Ir149 => b"\x1B$)C",
        Repertoire::Ir166 => b"\x1B-T",
        Repertoire::Ir87 => return Err(invalid("ISO-IR 87 cannot be designated to G1")),
    };
    output.extend_from_slice(bytes);
    Ok(())
}

fn decode_iso2022(declaration: Declaration, bytes: &[u8]) -> Result<String, Error> {
    let mut output = String::with_capacity(bytes.len());
    let mut cursor = 0;
    let mut g0 = None;
    let mut g1 = declaration.initial_g1;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x1B {
            let (next_g0, next_g1, consumed) = designation(&bytes[cursor..])
                .ok_or_else(|| invalid(format!("unsupported ISO 2022 escape at byte {cursor}")))?;
            if let Some(repertoire) = next_g0 {
                require_declared(declaration, repertoire, cursor)?;
                g0 = Some(repertoire);
            } else if next_g1.is_none() {
                g0 = None;
            }
            if let Some(repertoire) = next_g1 {
                require_declared(declaration, repertoire, cursor)?;
                g1 = Some(repertoire);
            }
            cursor += consumed;
            continue;
        }

        let byte = bytes[cursor];
        if let Some(Repertoire::Ir87) = g0 {
            let second = *bytes
                .get(cursor + 1)
                .ok_or_else(|| invalid("truncated ISO-IR 87 character"))?;
            if !(0x21..=0x7E).contains(&byte) || !(0x21..=0x7E).contains(&second) {
                return Err(invalid(format!("invalid ISO-IR 87 bytes at {cursor}")));
            }
            output.push_str(&decode_ir87_pair([byte, second])?);
            cursor += 2;
            continue;
        }
        if is_delimiter(byte) {
            if g0.is_some() || (declaration.initial_g1.is_some() && g1 != declaration.initial_g1) {
                return Err(invalid(format!(
                    "ISO 2022 character set is not reset at byte {cursor}"
                )));
            }
            output.push(char::from(byte));
            g0 = None;
            g1 = declaration.initial_g1;
            cursor += 1;
            continue;
        }
        if byte < 0x80 {
            output.push(char::from(byte));
            cursor += 1;
            continue;
        }

        let repertoire = g1.ok_or_else(|| {
            invalid(format!(
                "ISO 2022 G1 byte at {cursor} has no active character set"
            ))
        })?;
        match repertoire {
            Repertoire::Ir13 => {
                output.push_str(&decode_ir13(&bytes[cursor..cursor + 1])?);
                cursor += 1;
            }
            Repertoire::Ir149 => {
                let second = *bytes
                    .get(cursor + 1)
                    .ok_or_else(|| invalid("truncated ISO-IR 149 character"))?;
                output.push_str(&decode_ir149(&[byte, second])?);
                cursor += 2;
            }
            Repertoire::Ir87 => return Err(invalid("ISO-IR 87 cannot be invoked in G1")),
            _ => {
                output.push_str(&decode_with(repertoire.encoding(), &[byte])?);
                cursor += 1;
            }
        }
    }
    if g0.is_some() || (declaration.initial_g1.is_some() && g1 != declaration.initial_g1) {
        return Err(invalid(
            "ISO 2022 character set is not reset at the end of the value",
        ));
    }
    Ok(output)
}

fn designation(bytes: &[u8]) -> Option<(Option<Repertoire>, Option<Repertoire>, usize)> {
    if bytes.starts_with(b"\x1B(B") {
        return Some((None, None, 3));
    }
    if bytes.starts_with(b"\x1B)I") {
        return Some((None, Some(Repertoire::Ir13), 3));
    }
    if bytes.starts_with(b"\x1B$B") {
        return Some((Some(Repertoire::Ir87), None, 3));
    }
    if bytes.starts_with(b"\x1B$)C") {
        return Some((None, Some(Repertoire::Ir149), 4));
    }
    let repertoire = match bytes.get(2) {
        Some(b'A') if bytes.starts_with(b"\x1B-") => Repertoire::Ir100,
        Some(b'B') if bytes.starts_with(b"\x1B-") => Repertoire::Ir101,
        Some(b'C') if bytes.starts_with(b"\x1B-") => Repertoire::Ir109,
        Some(b'D') if bytes.starts_with(b"\x1B-") => Repertoire::Ir110,
        Some(b'F') if bytes.starts_with(b"\x1B-") => Repertoire::Ir126,
        Some(b'G') if bytes.starts_with(b"\x1B-") => Repertoire::Ir127,
        Some(b'H') if bytes.starts_with(b"\x1B-") => Repertoire::Ir138,
        Some(b'L') if bytes.starts_with(b"\x1B-") => Repertoire::Ir144,
        Some(b'T') if bytes.starts_with(b"\x1B-") => Repertoire::Ir166,
        _ => return None,
    };
    Some((None, Some(repertoire), 3))
}

fn require_declared(
    declaration: Declaration,
    repertoire: Repertoire,
    offset: usize,
) -> Result<(), Error> {
    if declaration.allowed & repertoire.bit() == 0 {
        Err(invalid(format!(
            "undeclared ISO 2022 designation at byte {offset}"
        )))
    } else {
        Ok(())
    }
}

fn decode_ir13(bytes: &[u8]) -> Result<String, Error> {
    if !valid_ir13(bytes) {
        return Err(invalid("text contains bytes outside ISO-IR 13"));
    }
    decode_with(all::WINDOWS_31J, bytes)
}

fn decode_ir87_pair(bytes: [u8; 2]) -> Result<String, Error> {
    decode_with(
        all::ISO_2022_JP,
        &[0x1B, b'$', b'B', bytes[0], bytes[1], 0x1B, b'(', b'B'],
    )
}

fn decode_ir149(bytes: &[u8]) -> Result<String, Error> {
    if !valid_ir149(bytes) {
        return Err(invalid("text contains bytes outside ISO-IR 149"));
    }
    decode_with(all::WINDOWS_949, bytes)
}

fn valid_ir13(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|byte| *byte < 0x80 || (0xA1..=0xDF).contains(byte))
}

fn valid_ir149(bytes: &[u8]) -> bool {
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] < 0x80 {
            cursor += 1;
            continue;
        }
        let Some(&second) = bytes.get(cursor + 1) else {
            return false;
        };
        if !(0xA1..=0xFE).contains(&bytes[cursor]) || !(0xA1..=0xFE).contains(&second) {
            return false;
        }
        cursor += 2;
    }
    true
}

fn is_delimiter(byte: u8) -> bool {
    matches!(byte, b'\\' | b'^' | b'=' | b'\r' | b'\n' | 0x0C)
}

fn decode_with(encoding: EncodingRef, bytes: &[u8]) -> Result<String, Error> {
    encoding
        .decode(bytes, DecoderTrap::Strict)
        .map_err(|message| {
            invalid(format!(
                "cannot decode DICOM text as {}: {message}",
                encoding.name()
            ))
        })
}

fn encode_with(encoding: EncodingRef, text: &str) -> Result<Vec<u8>, Error> {
    encoding
        .encode(text, EncoderTrap::Strict)
        .map_err(|message| {
            invalid(format!(
                "cannot encode DICOM text as {}: {message}",
                encoding.name()
            ))
        })
}

fn encode_round_trip(encoding: EncodingRef, text: &str) -> Result<Vec<u8>, Error> {
    let encoded = encode_with(encoding, text)?;
    if decode_with(encoding, &encoded).is_ok_and(|decoded| decoded == text) {
        Ok(encoded)
    } else {
        Err(invalid("DICOM character set does not round-trip this text"))
    }
}
