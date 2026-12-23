//! PLY header: magic, `format`, `comment`, `obj_info`, `element`,
//! `property`, `end_header`. Bounded everywhere: header size, element and
//! property counts, and every number is parsed with checked arithmetic.

/// Largest header accepted (the search for `end_header` stops here).
pub(crate) const MAX_HEADER_BYTES: usize = 1 << 20;
/// Elements per file.
pub(crate) const MAX_ELEMENTS: usize = 64;
/// Properties per element.
pub(crate) const MAX_PROPERTIES: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlyError {
    pub code: &'static str,
    pub message: String,
}

impl PlyError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    /// Add the element/row position to a data error.
    pub fn at(mut self, element: &str, row: u64) -> Self {
        self.message = format!("{} (element '{element}', row {row})", self.message);
        self
    }
}

pub(crate) type R<T> = Result<T, PlyError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Ascii,
    Little,
    Big,
}

impl Encoding {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Little => "binary_little_endian",
            Self::Big => "binary_big_endian",
        }
    }
}

/// A PLY scalar type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ty {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Ty {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "char" | "int8" => Self::I8,
            "uchar" | "uint8" => Self::U8,
            "short" | "int16" => Self::I16,
            "ushort" | "uint16" => Self::U16,
            "int" | "int32" => Self::I32,
            "uint" | "uint32" => Self::U32,
            "float" | "float32" => Self::F32,
            "double" | "float64" => Self::F64,
            _ => return None,
        })
    }
    /// The canonical (classic) keyword.
    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "char",
            Self::U8 => "uchar",
            Self::I16 => "short",
            Self::U16 => "ushort",
            Self::I32 => "int",
            Self::U32 => "uint",
            Self::F32 => "float",
            Self::F64 => "double",
        }
    }
    pub fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
    pub fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }
    /// Inclusive value range of an integer type.
    pub fn int_range(self) -> (i64, i64) {
        match self {
            Self::I8 => (i8::MIN.into(), i8::MAX.into()),
            Self::U8 => (0, u8::MAX.into()),
            Self::I16 => (i16::MIN.into(), i16::MAX.into()),
            Self::U16 => (0, u16::MAX.into()),
            Self::I32 => (i32::MIN.into(), i32::MAX.into()),
            Self::U32 => (0, u32::MAX.into()),
            Self::F32 | Self::F64 => (0, 0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Scalar(Ty),
    List { count: Ty, item: Ty },
}

impl Kind {
    pub fn describe(self) -> String {
        match self {
            Self::Scalar(t) => t.name().to_string(),
            Self::List { count, item } => format!("list {} {}", count.name(), item.name()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Prop {
    pub name: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Element {
    pub name: String,
    pub count: u64,
    pub props: Vec<Prop>,
}

impl Element {
    /// Fewest bytes one row can occupy: binary = fixed sizes plus list
    /// counts; ASCII = one byte per token plus a separator between tokens.
    pub fn min_row_bytes(&self, enc: Encoding) -> u64 {
        if enc == Encoding::Ascii {
            return (self.props.len() as u64 * 2).saturating_sub(1);
        }
        self.props
            .iter()
            .map(|p| match p.kind {
                Kind::Scalar(t) => t.size(),
                Kind::List { count, .. } => count.size(),
            } as u64)
            .sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Header {
    pub encoding: Encoding,
    pub comments: Vec<String>,
    pub obj_info: Vec<String>,
    pub elements: Vec<Element>,
    /// Header lines with an unknown keyword (kept verbatim, trimmed).
    pub unknown_lines: Vec<String>,
    /// Offset of the first body byte.
    pub body_start: usize,
}

fn bad(msg: impl Into<String>) -> PlyError {
    PlyError::new("PLY_BAD_HEADER", msg)
}

/// `text` shortened to a printable, bounded snippet.
pub(crate) fn snippet(s: &str) -> String {
    clip(s, 48)
}

/// `text` without control characters, cut to `max` characters.
pub(crate) fn clip(s: &str, max: usize) -> String {
    let t: String = s.chars().filter(|c| !c.is_control()).take(max).collect();
    if s.chars().count() > max { format!("{t}...") } else { t }
}

pub(crate) fn parse(data: &[u8]) -> R<Header> {
    let window = &data[..data.len().min(MAX_HEADER_BYTES)];
    let magic = window.starts_with(b"ply\n") || window.starts_with(b"ply\r\n");
    if !magic {
        return Err(PlyError::new("PLY_BAD_MAGIC", "not a PLY file: the first line must be exactly 'ply'"));
    }
    let mut pos = 0usize;
    let mut encoding = None;
    let mut comments = Vec::new();
    let mut obj_info = Vec::new();
    let mut elements: Vec<Element> = Vec::new();
    let mut unknown_lines = Vec::new();
    let mut first = true;
    loop {
        let rest = &window[pos..];
        let Some(nl) = rest.iter().position(|&b| b == b'\n') else {
            let why = if data.len() > MAX_HEADER_BYTES { "header larger than 1 MiB" } else { "no 'end_header' line" };
            return Err(PlyError::new("PLY_HEADER_UNTERMINATED", why));
        };
        let line = String::from_utf8_lossy(&rest[..nl]).into_owned();
        pos += nl + 1;
        let line = line.trim_end_matches('\r');
        if first {
            first = false;
            continue; // the magic line
        }
        let mut tok = line.split_ascii_whitespace();
        let Some(key) = tok.next() else { continue };
        let args: Vec<&str> = tok.collect();
        match key {
            "end_header" => break,
            "comment" => comments.push(line.trim_start()["comment".len()..].trim().to_string()),
            "obj_info" => obj_info.push(line.trim_start()["obj_info".len()..].trim().to_string()),
            "format" => {
                if encoding.is_some() {
                    return Err(bad("more than one 'format' line"));
                }
                let [enc, ver] = args[..] else { return Err(bad(format!("malformed format line '{}'", snippet(line)))) };
                encoding = Some(match enc {
                    "ascii" => Encoding::Ascii,
                    "binary_little_endian" => Encoding::Little,
                    "binary_big_endian" => Encoding::Big,
                    other => return Err(PlyError::new("PLY_UNSUPPORTED_FORMAT", format!("unknown encoding '{}'", snippet(other)))),
                });
                if ver != "1.0" {
                    return Err(PlyError::new("PLY_UNSUPPORTED_VERSION", format!("PLY version '{}' is not supported (only 1.0)", snippet(ver))));
                }
            }
            "element" => {
                let [name, count] = args[..] else { return Err(bad(format!("malformed element line '{}'", snippet(line)))) };
                let count: u64 = count.parse().map_err(|_| bad(format!("element '{}' has an invalid count '{}'", snippet(name), snippet(count))))?;
                if elements.len() >= MAX_ELEMENTS {
                    return Err(bad(format!("more than {MAX_ELEMENTS} elements")));
                }
                elements.push(Element { name: name.to_string(), count, props: Vec::new() });
            }
            "property" => {
                let Some(el) = elements.last_mut() else { return Err(bad("'property' before any 'element'")) };
                if el.props.len() >= MAX_PROPERTIES {
                    return Err(bad(format!("element '{}' has more than {MAX_PROPERTIES} properties", el.name)));
                }
                let (kind, name) = match args[..] {
                    ["list", ct, it, name] => {
                        let (Some(count), Some(item)) = (Ty::parse(ct), Ty::parse(it)) else {
                            return Err(bad(format!("unknown list type in '{}'", snippet(line))));
                        };
                        if count.is_float() {
                            return Err(bad(format!("list count type '{ct}' must be an integer type")));
                        }
                        (Kind::List { count, item }, name)
                    }
                    [ty, name] => {
                        let Some(t) = Ty::parse(ty) else { return Err(bad(format!("unknown property type '{}'", snippet(ty)))) };
                        (Kind::Scalar(t), name)
                    }
                    _ => return Err(bad(format!("malformed property line '{}'", snippet(line)))),
                };
                if el.props.iter().any(|p| p.name == name) {
                    return Err(bad(format!("element '{}' declares property '{}' twice", el.name, snippet(name))));
                }
                el.props.push(Prop { name: name.to_string(), kind });
            }
            _ => unknown_lines.push(snippet(line)),
        }
    }
    let Some(encoding) = encoding else { return Err(bad("missing 'format' line")) };
    Ok(Header { encoding, comments, obj_info, elements, unknown_lines, body_start: pos })
}
