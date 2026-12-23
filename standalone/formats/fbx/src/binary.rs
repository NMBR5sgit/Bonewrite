//! FBX 7.4 binary container: a node tree encoder, plus a strict decoder used
//! by tests and diagnostics. Container layout per ADR-0016 (32-bit records,
//! 13-byte null records, fixed FileId/CreationTime pair, SDK-style footer).

pub const VERSION: u32 = 7400;
pub const HEAD_MAGIC: &[u8; 23] = b"Kaydara FBX Binary  \x00\x1a\x00";
/// The FileId / CreationTime pair that FBX readers accept together with
/// [`FOOT_ID`]; fixed, which also makes output deterministic.
pub const FILE_ID: [u8; 16] = [0x28, 0xb3, 0x2a, 0xeb, 0xb6, 0x24, 0xcc, 0xc2, 0xbf, 0xc8, 0xb0, 0x2a, 0xa9, 0x2b, 0xfc, 0xf1];
pub const CREATION_TIME: &str = "1970-01-01 10:00:00:000";
pub const FOOT_ID: [u8; 16] = [0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e];
pub const FOOT_MAGIC: [u8; 16] = [0xf8, 0x5a, 0x8c, 0x6a, 0xde, 0xf5, 0xd9, 0x7e, 0xec, 0xe9, 0x0c, 0xe3, 0x75, 0x8f, 0x29, 0x0b];
const NULL_RECORD: [u8; 13] = [0; 13];
/// Records that FBX readers expect to be closed by a null record even
/// without children.
const ALWAYS_SENTINEL: [&str; 2] = ["AnimationStack", "AnimationLayer"];

#[derive(Debug, Clone, PartialEq)]
pub enum Prop {
    I16(i16),
    Bool(bool),
    I32(i32),
    F32(f32),
    F64(f64),
    I64(i64),
    Bools(Vec<bool>),
    I32s(Vec<i32>),
    I64s(Vec<i64>),
    F32s(Vec<f32>),
    F64s(Vec<f64>),
    Str(Vec<u8>),
    Raw(Vec<u8>),
}

impl Prop {
    pub fn str(s: &str) -> Self {
        Prop::Str(s.as_bytes().to_vec())
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Prop::Str(b) => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Prop::I16(v) => Some(v.into()),
            Prop::I32(v) => Some(v.into()),
            Prop::I64(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Prop::F32(v) => Some(v.into()),
            Prop::F64(v) => Some(v),
            _ => self.as_i64().map(|v| v as f64),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub name: String,
    pub props: Vec<Prop>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn new(name: &str) -> Self {
        Self { name: name.to_string(), props: Vec::new(), children: Vec::new() }
    }
    /// Builder: append a property.
    pub fn p(mut self, p: impl Into<Prop>) -> Self {
        self.props.push(p.into());
        self
    }
    /// Builder: append a child.
    pub fn c(mut self, child: Node) -> Self {
        self.children.push(child);
        self
    }
    pub fn push(&mut self, child: Node) {
        self.children.push(child);
    }
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
}

impl From<i16> for Prop {
    fn from(v: i16) -> Self {
        Prop::I16(v)
    }
}
impl From<bool> for Prop {
    fn from(v: bool) -> Self {
        Prop::Bool(v)
    }
}
impl From<i32> for Prop {
    fn from(v: i32) -> Self {
        Prop::I32(v)
    }
}
impl From<f32> for Prop {
    fn from(v: f32) -> Self {
        Prop::F32(v)
    }
}
impl From<f64> for Prop {
    fn from(v: f64) -> Self {
        Prop::F64(v)
    }
}
impl From<i64> for Prop {
    fn from(v: i64) -> Self {
        Prop::I64(v)
    }
}
impl From<&str> for Prop {
    fn from(v: &str) -> Self {
        Prop::str(v)
    }
}
impl From<Vec<i32>> for Prop {
    fn from(v: Vec<i32>) -> Self {
        Prop::I32s(v)
    }
}
impl From<Vec<f64>> for Prop {
    fn from(v: Vec<f64>) -> Self {
        Prop::F64s(v)
    }
}
impl From<Vec<i64>> for Prop {
    fn from(v: Vec<i64>) -> Self {
        Prop::I64s(v)
    }
}

// ------------------------------------------------------------------ encode

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_array<T: Copy>(out: &mut Vec<u8>, tag: u8, v: &[T], bytes: impl Fn(T) -> Vec<u8>, elem: usize) -> Result<(), String> {
    let n = u32::try_from(v.len()).map_err(|_| "array too long for FBX 7.4".to_string())?;
    let len = u32::try_from(v.len() * elem).map_err(|_| "array too large for FBX 7.4".to_string())?;
    out.push(tag);
    put_u32(out, n);
    put_u32(out, 0); // encoding: raw
    put_u32(out, len);
    for &x in v {
        out.extend_from_slice(&bytes(x));
    }
    Ok(())
}

/// `-0.0` is written as `+0.0`, so equal scenes give equal bytes.
fn z64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}
fn z32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn encode_prop(out: &mut Vec<u8>, p: &Prop) -> Result<(), String> {
    match p {
        Prop::I16(v) => {
            out.push(b'Y');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::Bool(v) => {
            out.push(b'C');
            out.push(u8::from(*v));
        }
        Prop::I32(v) => {
            out.push(b'I');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::F32(v) => {
            out.push(b'F');
            out.extend_from_slice(&z32(*v).to_le_bytes());
        }
        Prop::F64(v) => {
            out.push(b'D');
            out.extend_from_slice(&z64(*v).to_le_bytes());
        }
        Prop::I64(v) => {
            out.push(b'L');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::Bools(v) => put_array(out, b'b', v, |x| vec![u8::from(x)], 1)?,
        Prop::I32s(v) => put_array(out, b'i', v, |x| x.to_le_bytes().to_vec(), 4)?,
        Prop::I64s(v) => put_array(out, b'l', v, |x| x.to_le_bytes().to_vec(), 8)?,
        Prop::F32s(v) => put_array(out, b'f', v, |x| z32(x).to_le_bytes().to_vec(), 4)?,
        Prop::F64s(v) => put_array(out, b'd', v, |x| z64(x).to_le_bytes().to_vec(), 8)?,
        Prop::Str(b) | Prop::Raw(b) => {
            out.push(if matches!(p, Prop::Str(_)) { b'S' } else { b'R' });
            put_u32(out, u32::try_from(b.len()).map_err(|_| "string too long for FBX 7.4".to_string())?);
            out.extend_from_slice(b);
        }
    }
    Ok(())
}

fn offset(out: &[u8]) -> Result<u32, String> {
    u32::try_from(out.len()).map_err(|_| "file exceeds the 4 GiB FBX 7.4 limit".to_string())
}

fn encode_node(out: &mut Vec<u8>, n: &Node, is_last: bool) -> Result<(), String> {
    let name = n.name.as_bytes();
    let name_len = u8::try_from(name.len()).map_err(|_| format!("node name longer than 255 bytes: {}", n.name))?;
    let head = out.len();
    out.extend_from_slice(&[0; 12]);
    out.push(name_len);
    out.extend_from_slice(name);
    let props_start = out.len();
    for p in &n.props {
        encode_prop(out, p)?;
    }
    let props_len = u32::try_from(out.len() - props_start).map_err(|_| "property list too large".to_string())?;
    if !n.children.is_empty() {
        let last = n.children.len() - 1;
        for (i, c) in n.children.iter().enumerate() {
            encode_node(out, c, i == last)?;
        }
        out.extend_from_slice(&NULL_RECORD);
    } else if (n.props.is_empty() && !is_last) || ALWAYS_SENTINEL.contains(&n.name.as_str()) {
        out.extend_from_slice(&NULL_RECORD);
    }
    let end = offset(out)?;
    let num_props = u32::try_from(n.props.len()).map_err(|_| "too many properties".to_string())?;
    out[head..head + 4].copy_from_slice(&end.to_le_bytes());
    out[head + 4..head + 8].copy_from_slice(&num_props.to_le_bytes());
    out[head + 8..head + 12].copy_from_slice(&props_len.to_le_bytes());
    Ok(())
}

/// Encode a whole file from its top-level nodes.
pub fn encode(top: &[Node]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(1 << 16);
    out.extend_from_slice(HEAD_MAGIC);
    put_u32(&mut out, VERSION);
    if let Some(last) = top.len().checked_sub(1) {
        for (i, n) in top.iter().enumerate() {
            encode_node(&mut out, n, i == last)?;
        }
    }
    out.extend_from_slice(&NULL_RECORD);
    out.extend_from_slice(&FOOT_ID);
    out.extend_from_slice(&[0; 4]);
    let pad = match out.len() % 16 {
        0 => 16,
        r => 16 - r,
    };
    out.resize(out.len() + pad, 0);
    put_u32(&mut out, VERSION);
    out.resize(out.len() + 120, 0);
    out.extend_from_slice(&FOOT_MAGIC);
    offset(&out)?;
    Ok(out)
}

// ------------------------------------------------------------------ decode

struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| format!("truncated at byte {}", self.at))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "u32")?))
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], String> {
        self.take(N)?.try_into().map_err(|_| "array".to_string())
    }
}

fn decode_array<T>(c: &mut Cursor<'_>, elem: usize, f: impl Fn(&[u8]) -> T) -> Result<Vec<T>, String> {
    let n = c.u32()? as usize;
    let enc = c.u32()?;
    let len = c.u32()? as usize;
    if enc != 0 {
        return Err(format!("compressed arrays are not decoded here (encoding {enc})"));
    }
    if n.checked_mul(elem) != Some(len) {
        return Err(format!("array length mismatch: {n} × {elem} != {len}"));
    }
    Ok(c.take(len)?.chunks_exact(elem).map(f).collect())
}

fn decode_prop(c: &mut Cursor<'_>) -> Result<Prop, String> {
    let t = c.u8()?;
    Ok(match t {
        b'Y' => Prop::I16(i16::from_le_bytes(c.arr()?)),
        b'C' => Prop::Bool(c.u8()? != 0),
        b'I' => Prop::I32(i32::from_le_bytes(c.arr()?)),
        b'F' => Prop::F32(f32::from_le_bytes(c.arr()?)),
        b'D' => Prop::F64(f64::from_le_bytes(c.arr()?)),
        b'L' => Prop::I64(i64::from_le_bytes(c.arr()?)),
        b'b' => Prop::Bools(decode_array(c, 1, |b| b[0] != 0)?),
        b'i' => Prop::I32s(decode_array(c, 4, |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))?),
        b'l' => Prop::I64s(decode_array(c, 8, |b| i64::from_le_bytes(b.try_into().unwrap_or([0; 8])))?),
        b'f' => Prop::F32s(decode_array(c, 4, |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))?),
        b'd' => Prop::F64s(decode_array(c, 8, |b| f64::from_le_bytes(b.try_into().unwrap_or([0; 8])))?),
        b'S' | b'R' => {
            let n = c.u32()? as usize;
            let b = c.take(n)?.to_vec();
            if t == b'S' { Prop::Str(b) } else { Prop::Raw(b) }
        }
        other => return Err(format!("unknown property type {other:#04x}")),
    })
}

/// `None` at a null record.
fn decode_node(c: &mut Cursor<'_>, depth: u32) -> Result<Option<Node>, String> {
    if depth > 64 {
        return Err("nesting deeper than 64".into());
    }
    let start = c.at;
    let end = c.u32()? as usize;
    let num_props = c.u32()?;
    let props_len = c.u32()? as usize;
    let name_len = c.u8()? as usize;
    if end == 0 && num_props == 0 && props_len == 0 && name_len == 0 {
        return Ok(None);
    }
    if end <= start || end > c.b.len() {
        return Err(format!("record at {start} has bad end offset {end}"));
    }
    let name = String::from_utf8(c.take(name_len)?.to_vec()).map_err(|_| "non-UTF-8 node name".to_string())?;
    let pstart = c.at;
    let mut props = Vec::with_capacity(num_props.min(1 << 16) as usize);
    for _ in 0..num_props {
        props.push(decode_prop(c)?);
    }
    if c.at - pstart != props_len {
        return Err(format!("{name}: property length {} != declared {props_len}", c.at - pstart));
    }
    let mut children = Vec::new();
    while c.at < end {
        match decode_node(c, depth + 1)? {
            Some(n) => children.push(n),
            None => break,
        }
    }
    if c.at != end {
        return Err(format!("{name}: record ends at {} but declares {end}", c.at));
    }
    Ok(Some(Node { name, props, children }))
}

/// Decode a file written by [`encode`] (or any uncompressed 7.4 binary).
/// Returns the top-level nodes; checks header, offsets and footer.
pub fn decode(b: &[u8]) -> Result<Vec<Node>, String> {
    if b.len() < 27 || &b[..23] != HEAD_MAGIC {
        return Err("not an FBX binary file".into());
    }
    let version = u32::from_le_bytes([b[23], b[24], b[25], b[26]]);
    if version >= 7500 {
        return Err(format!("version {version} uses 64-bit records; not supported by this decoder"));
    }
    let mut c = Cursor { b, at: 27 };
    let mut top = Vec::new();
    while let Some(n) = decode_node(&mut c, 0)? {
        top.push(n);
    }
    let tail = &b[c.at..];
    if !tail.starts_with(&FOOT_ID) || !tail.ends_with(&FOOT_MAGIC) {
        return Err("footer missing or damaged".into());
    }
    Ok(top)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Node> {
        vec![
            Node::new("Header").c(Node::new("Version").p(1003i32)).c(Node::new("Empty")).c(Node::new("Last")),
            Node::new("Values")
                .p(-3i16)
                .p(true)
                .p(7i32)
                .p(1.5f32)
                .p(2.25f64)
                .p(-9i64)
                .p(vec![1i32, -2])
                .p(vec![0.5f64])
                .p(vec![4i64])
                .p(Prop::F32s(vec![1.0]))
                .p(Prop::Bools(vec![true, false]))
                .p("text\x00\x01Model")
                .p(Prop::Raw(vec![0, 255])),
            Node::new("AnimationStack").p(1i64),
        ]
    }

    #[test]
    fn encode_decode_round_trip_and_layout() {
        let top = sample();
        let b = encode(&top).unwrap();
        assert!(b.starts_with(HEAD_MAGIC));
        assert_eq!(&b[23..27], &7400u32.to_le_bytes());
        assert_eq!(decode(&b).unwrap(), top);
        assert!(b.ends_with(&FOOT_MAGIC));
        // version after the alignment padding, then 120 zeros, then magic
        let v = b.len() - 16 - 120 - 4;
        assert_eq!(&b[v..v + 4], &7400u32.to_le_bytes());
        assert!(b[v + 4..v + 124].iter().all(|&x| x == 0));
        assert_eq!((v) % 16, 0, "version is 16-byte aligned");
        assert_eq!(encode(&top).unwrap(), b, "deterministic");
    }

    /// Bytes before the footer (alignment padding would hide differences).
    fn body_len(top: &[Node]) -> usize {
        let b = encode(top).unwrap();
        b.windows(16).position(|w| w == FOOT_ID).unwrap()
    }

    #[test]
    fn sentinel_rules_follow_the_sdk() {
        // Property-less leaf: null record unless it is the last child.
        let with = body_len(&[Node::new("A").c(Node::new("E")).c(Node::new("L").p(1i32))]);
        let without = body_len(&[Node::new("A").c(Node::new("L").p(1i32)).c(Node::new("E"))]);
        assert_eq!(with, without + 13);
        // AnimationStack always gets one, even with properties and no children.
        let a = body_len(&[Node::new("X").c(Node::new("AnimationStack").p(1i64)).c(Node::new("Y").p(1i32))]);
        let b = body_len(&[Node::new("X").c(Node::new("AnimationStacX").p(1i64)).c(Node::new("Y").p(1i32))]);
        assert_eq!(a, b + 13);
    }

    #[test]
    fn decoder_rejects_damage_without_panicking() {
        let b = encode(&sample()).unwrap();
        assert!(decode(&b[..10]).is_err());
        assert!(decode(b"Kaydara FBX Binary  \x00\x1a\x00\x40\x1f\x00\x00").is_err());
        for cut in (27..b.len()).step_by(7) {
            let _ = decode(&b[..cut]);
        }
        let mut flipped = b.clone();
        for i in (27..flipped.len()).step_by(13) {
            flipped[i] ^= 0x5a;
            let _ = decode(&flipped);
        }
        let mut bad = b.clone();
        bad[27] = 0xff; // first record end offset far past EOF
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn negative_zero_is_canonical() {
        let a = encode(&[Node::new("V").p(-0.0f64).p(-0.0f32).p(vec![-0.0f64, 1.0])]).unwrap();
        let b = encode(&[Node::new("V").p(0.0f64).p(0.0f32).p(vec![0.0f64, 1.0])]).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn limits_are_errors() {
        assert!(encode(&[Node::new(&"x".repeat(256))]).is_err());
    }
}
