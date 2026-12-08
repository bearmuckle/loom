//! Typed decoding of a frame body.
//!
//! The body is read by a non-generic token reader, and only a short dispatch
//! from a token to a visitor call is generic. A general MessagePack
//! deserializer repeats its whole marker parser in every message type's
//! decoding code instead; a browser compiles that code on first use, while
//! answers wait, so the generic part is kept as small as a JSON decoder's.
//!
//! The accepted shapes are the ones `rmp_serde::to_vec_named` writes: structs
//! as maps of field names, `None` and unit as nil, a unit struct as an empty
//! array, a unit variant as its name, other variants as a one-entry map from
//! the name to the content, and bytes as binary. The format is not
//! human-readable, so identifiers arrive as bytes.

use serde::de::{
    self, DeserializeSeed, Deserializer as _, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};

/// How deeply arrays and maps may nest, so a hostile frame cannot exhaust the
/// stack.
const MAX_DEPTH: usize = 128;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DecodeError(String);

impl de::Error for DecodeError {
    fn custom<T: std::fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

fn error(message: &str) -> DecodeError {
    DecodeError(message.to_owned())
}

/// Decodes one value from a whole body.
pub fn from_slice<'de, T: de::Deserialize<'de>>(body: &'de [u8]) -> Result<T, DecodeError> {
    let mut reader = Reader {
        body,
        at: 0,
        depth: 0,
    };
    let value = T::deserialize(&mut reader)?;
    if reader.at != body.len() {
        return Err(error("the body continues after its value"));
    }
    Ok(value)
}

#[derive(Clone, Copy)]
enum Token<'de> {
    Nil,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    F32(f32),
    F64(f64),
    Str(&'de str),
    Bin(&'de [u8]),
    Array(usize),
    Map(usize),
}

struct Reader<'de> {
    body: &'de [u8],
    at: usize,
    depth: usize,
}

impl<'de> Reader<'de> {
    fn take(&mut self, length: usize) -> Result<&'de [u8], DecodeError> {
        let end = self
            .at
            .checked_add(length)
            .filter(|end| *end <= self.body.len())
            .ok_or_else(|| error("the body ends inside a value"))?;
        let bytes = &self.body[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn uint(&mut self, width: usize) -> Result<u64, DecodeError> {
        Ok(self
            .take(width)?
            .iter()
            .fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }

    fn length(&mut self, width: usize) -> Result<usize, DecodeError> {
        let length = self.uint(width)?;
        usize::try_from(length).map_err(|_| error("a length does not fit in memory"))
    }

    fn str(&mut self, length: usize) -> Result<Token<'de>, DecodeError> {
        let bytes = self.take(length)?;
        std::str::from_utf8(bytes)
            .map(Token::Str)
            .map_err(|_| error("a string is not valid UTF-8"))
    }

    fn peek_marker(&self) -> Result<u8, DecodeError> {
        self.body
            .get(self.at)
            .copied()
            .ok_or_else(|| error("the body ends before a value"))
    }

    /// Reads the next token; the contents of an array or map follow it.
    fn next(&mut self) -> Result<Token<'de>, DecodeError> {
        let marker = self.peek_marker()?;
        self.at += 1;
        Ok(match marker {
            0x00..=0x7f => Token::Unsigned(u64::from(marker)),
            0x80..=0x8f => Token::Map(usize::from(marker & 0x0f)),
            0x90..=0x9f => Token::Array(usize::from(marker & 0x0f)),
            0xa0..=0xbf => return self.str(usize::from(marker & 0x1f)),
            0xc0 => Token::Nil,
            0xc2 => Token::Bool(false),
            0xc3 => Token::Bool(true),
            0xc4..=0xc6 => {
                let length = self.length(1 << (marker - 0xc4))?;
                Token::Bin(self.take(length)?)
            }
            0xca => Token::F32(f32::from_bits(self.uint(4)? as u32)),
            0xcb => Token::F64(f64::from_bits(self.uint(8)?)),
            0xcc..=0xcf => Token::Unsigned(self.uint(1 << (marker - 0xcc))?),
            0xd0..=0xd3 => {
                let width = 1 << (marker - 0xd0);
                let value = self.uint(width)?;
                let shift = 64 - 8 * width as u32;
                Token::Signed(((value << shift) as i64) >> shift)
            }
            0xd9..=0xdb => {
                let length = self.length(1 << (marker - 0xd9))?;
                return self.str(length);
            }
            0xdc | 0xdd => Token::Array(self.length(2 << (marker - 0xdc))?),
            0xde | 0xdf => Token::Map(self.length(2 << (marker - 0xde))?),
            0xe0..=0xff => Token::Signed(i64::from(marker as i8)),
            _ => return Err(error("the body holds an unsupported MessagePack type")),
        })
    }

    fn enter(&mut self) -> Result<(), DecodeError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(error("the body nests too deeply"));
        }
        Ok(())
    }

    /// Steps over one value, contents included.
    fn skip(&mut self) -> Result<(), DecodeError> {
        let mut pending = 1usize;
        while pending > 0 {
            pending -= 1;
            pending = match self.next()? {
                Token::Array(length) => pending.checked_add(length),
                Token::Map(length) => length.checked_mul(2).and_then(|n| pending.checked_add(n)),
                _ => Some(pending),
            }
            .ok_or_else(|| error("a container is too long"))?;
        }
        Ok(())
    }

    fn visit_token<V: Visitor<'de>>(
        &mut self,
        token: Token<'de>,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        match token {
            Token::Nil => visitor.visit_unit(),
            Token::Bool(value) => visitor.visit_bool(value),
            Token::Unsigned(value) => visitor.visit_u64(value),
            Token::Signed(value) => visitor.visit_i64(value),
            Token::F32(value) => visitor.visit_f32(value),
            Token::F64(value) => visitor.visit_f64(value),
            Token::Str(value) => visitor.visit_borrowed_str(value),
            Token::Bin(value) => visitor.visit_borrowed_bytes(value),
            Token::Array(length) => {
                self.enter()?;
                let value = visitor.visit_seq(Items {
                    reader: self,
                    left: length,
                })?;
                self.depth -= 1;
                Ok(value)
            }
            Token::Map(length) => {
                self.enter()?;
                let value = visitor.visit_map(Items {
                    reader: self,
                    left: length,
                })?;
                self.depth -= 1;
                Ok(value)
            }
        }
    }
}

impl<'de> de::Deserializer<'de> for &mut Reader<'de> {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        let token = self.next()?;
        self.visit_token(token, visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        if self.peek_marker()? == 0xc0 {
            self.at += 1;
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        match self.next()? {
            Token::Nil | Token::Array(0) => visitor.visit_unit(),
            _ => Err(error("expected a unit value")),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        match self.next()? {
            Token::Str(variant) => visitor.visit_enum(variant.into_deserializer()),
            Token::Map(1) => {
                self.enter()?;
                let value = visitor.visit_enum(Variant { reader: self })?;
                self.depth -= 1;
                Ok(value)
            }
            _ => Err(error("expected an enum variant")),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        self.skip()?;
        visitor.visit_unit()
    }

    fn is_human_readable(&self) -> bool {
        false
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct map struct identifier
    }
}

struct Items<'a, 'de> {
    reader: &'a mut Reader<'de>,
    left: usize,
}

impl<'de> SeqAccess<'de> for Items<'_, 'de> {
    type Error = DecodeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, DecodeError> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        seed.deserialize(&mut *self.reader).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        // Bounded so a declared length cannot reserve more than the body holds.
        Some(self.left.min(self.reader.body.len() - self.reader.at))
    }
}

impl<'de> MapAccess<'de> for Items<'_, 'de> {
    type Error = DecodeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DecodeError> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        seed.deserialize(&mut *self.reader).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, DecodeError> {
        seed.deserialize(&mut *self.reader)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.left.min(self.reader.body.len() - self.reader.at))
    }
}

/// A one-entry map from a variant name to its content.
struct Variant<'a, 'de> {
    reader: &'a mut Reader<'de>,
}

impl<'de> EnumAccess<'de> for Variant<'_, 'de> {
    type Error = DecodeError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self), DecodeError> {
        let name = seed.deserialize(&mut *self.reader)?;
        Ok((name, self))
    }
}

impl<'de> VariantAccess<'de> for Variant<'_, 'de> {
    type Error = DecodeError;

    fn unit_variant(self) -> Result<(), DecodeError> {
        self.reader.deserialize_unit(de::IgnoredAny).map(|_| ())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, DecodeError> {
        seed.deserialize(&mut *self.reader)
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        self.reader.deserialize_any(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        self.reader.deserialize_any(visitor)
    }
}

#[cfg(test)]
mod tests;
