//! 从 APK 里懒提取应用图标。
//!
//! fdroidserver 对 R8 资源混淆过的包（Flutter release 常态：res/BW.png 这种
//! 短资源名）提不出图标，索引里 icon 是 null，界面上只剩首字母徽章。
//! 这里自己来：解析二进制 AndroidManifest 拿 `application@icon` 的资源 ID，
//! 再查 resources.arsc 解析成真实文件路径，从 zip 里把图标掏出来。
//!
//! 图标的几种形态与处理：
//!
//! 1. 直接是 png/webp —— 原样透传（aapt2 存 png 不压缩）；
//! 2. 自适应图标，前景是位图 —— SVG 包一层（背景色 `<rect>` + data URI 内嵌前景）；
//! 3. 矢量 drawable（直接用或当前景）—— **转成 SVG 文本**让浏览器渲染：
//!    pathData 语法和 SVG `d` 属性同源，纯文本变换，不写光栅化器。
//!    描边/填充色里的 `@color` 引用顺路查 arsc 解析成具体色值。
//!
//! 输出统一是 svg（位图直取时是 png/webp），上层按 `<包名>_<versionCode>.<ext>`
//! 缓存在 `icons-cache/`，下次直接走磁盘；提不出来返回 None，界面回退首字母徽章。
//!
//! APK 读取用 seek + 局部读（尾部中央目录 + 目标条目），不整包进内存。

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

// ---------------------------------------------------------------------------
// 最小 zip 读取器（seek 式）
// ---------------------------------------------------------------------------

struct ZipEntry {
    method: u16,
    compressed_size: usize,
    local_offset: u64,
}

pub struct ApkFile {
    file: std::fs::File,
    entries: Vec<(String, ZipEntry)>,
}

const EOCD_MIN: usize = 22;

impl ApkFile {
    pub fn open(path: &Path) -> Option<ApkFile> {
        let mut file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < EOCD_MIN as u64 {
            return None;
        }
        // 读尾部窗口找 EOCD + 中央目录。中央目录通常几百 KB，4MB 窗口足够。
        let tail_len = len.min(4 * 1024 * 1024) as usize;
        let tail_start = (len - tail_len as u64) as usize;
        file.seek(SeekFrom::Start(tail_start as u64)).ok()?;
        let mut tail = vec![0u8; tail_len];
        file.read_exact(&mut tail).ok()?;

        let mut eocd = None;
        let mut i = tail.len() - EOCD_MIN;
        loop {
            if &tail[i..i + 4] == b"PK\x05\x06" {
                eocd = Some(i);
                break;
            }
            if i == 0 {
                return None;
            }
            i -= 1;
        }
        let eocd = eocd?;
        let count = u16::from_le_bytes(tail[eocd + 10..eocd + 12].try_into().ok()?) as usize;
        let cd_off = u32::from_le_bytes(tail[eocd + 16..eocd + 20].try_into().ok()?) as usize;
        if cd_off < tail_start {
            return None; // 中央目录不在窗口内（APK > 4GB 之类），放弃
        }
        let mut entries = Vec::with_capacity(count.min(1 << 17));
        let mut off = cd_off - tail_start;
        for _ in 0..count {
            if off + 46 > tail.len() || &tail[off..off + 4] != b"PK\x01\x02" {
                return None;
            }
            let method = u16::from_le_bytes(tail[off + 10..off + 12].try_into().ok()?);
            let csize = u32::from_le_bytes(tail[off + 20..off + 24].try_into().ok()?) as usize;
            let name_len = u16::from_le_bytes(tail[off + 28..off + 30].try_into().ok()?) as usize;
            let extra_len = u16::from_le_bytes(tail[off + 30..off + 32].try_into().ok()?) as usize;
            let comment_len =
                u16::from_le_bytes(tail[off + 32..off + 34].try_into().ok()?) as usize;
            let lho = u32::from_le_bytes(tail[off + 42..off + 46].try_into().ok()?) as u64;
            if off + 46 + name_len > tail.len() {
                return None;
            }
            let name = String::from_utf8_lossy(&tail[off + 46..off + 46 + name_len]).into_owned();
            entries.push((
                name,
                ZipEntry {
                    method,
                    compressed_size: csize,
                    local_offset: lho,
                },
            ));
            off += 46 + name_len + extra_len + comment_len;
        }
        Some(ApkFile { file, entries })
    }

    pub fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let (_, entry) = self.entries.iter().find(|(n, _)| n == name)?;
        let lho = entry.local_offset as usize;
        self.file.seek(SeekFrom::Start(entry.local_offset)).ok()?;
        let mut head = [0u8; 30];
        self.file.read_exact(&mut head).ok()?;
        if &head[0..4] != b"PK\x03\x04" {
            return None;
        }
        let name_len = u16::from_le_bytes(head[26..28].try_into().ok()?) as usize;
        let extra_len = u16::from_le_bytes(head[28..30].try_into().ok()?) as usize;
        self.file
            .seek(SeekFrom::Start((lho + 30 + name_len + extra_len) as u64))
            .ok()?;
        let mut raw = vec![0u8; entry.compressed_size];
        self.file.read_exact(&mut raw).ok()?;
        match entry.method {
            0 => Some(raw),
            // zip 里的 method 8 是裸 DEFLATE，没有 zlib 头尾
            8 => inflate_raw(&raw),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// DEFLATE 解压（puff 风格，只解不压）
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bitbuf: u32,
    bitcnt: u32,
}

impl<'a> BitReader<'a> {
    fn bits(&mut self, need: u32) -> Option<u32> {
        while self.bitcnt < need {
            let byte = *self.data.get(self.pos)? as u32;
            self.pos += 1;
            self.bitbuf |= byte << self.bitcnt;
            self.bitcnt += 8;
        }
        let value = self.bitbuf & ((1u32 << need) - 1);
        self.bitbuf >>= need;
        self.bitcnt -= need;
        Some(value)
    }
}

struct Huff {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Option<Huff> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut symbols = Vec::with_capacity(lengths.len());
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return None;
            }
            for (sym, &l) in lengths.iter().enumerate() {
                if l as usize == len {
                    symbols.push(sym as u16);
                }
            }
        }
        Some(Huff { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Option<u16> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for len in 1..16 {
            code |= br.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return self.symbols.get(index + (code - first) as usize).copied();
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate_block(br: &mut BitReader, out: &mut Vec<u8>, lit: &Huff, dist: &Huff) -> Option<()> {
    loop {
        let sym = lit.decode(br)?;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Some(()),
            257..=285 => {
                let s = (sym - 257) as usize;
                let len = LEN_BASE[s] as usize + br.bits(LEN_EXTRA[s] as u32)? as usize;
                let dsym = dist.decode(br)? as usize;
                if dsym >= 30 {
                    return None;
                }
                let d = DIST_BASE[dsym] as usize + br.bits(DIST_EXTRA[dsym] as u32)? as usize;
                if d > out.len() {
                    return None;
                }
                let from = out.len() - d;
                for k in 0..len {
                    let byte = out[from + k];
                    out.push(byte);
                }
            }
            _ => return None,
        }
    }
}

fn fixed_tables() -> (Huff, Huff) {
    let mut lit_lens = [0u8; 288];
    for (i, l) in lit_lens.iter_mut().enumerate() {
        *l = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    (
        Huff::new(&lit_lens).expect("固定字面量表必然合法"),
        Huff::new(&[5u8; 30]).expect("固定距离表必然合法"),
    )
}

/// 原始 DEFLATE 流。
fn inflate_raw(data: &[u8]) -> Option<Vec<u8>> {
    let mut br = BitReader {
        data,
        pos: 0,
        bitbuf: 0,
        bitcnt: 0,
    };
    let mut out = Vec::with_capacity(data.len() * 4);
    loop {
        let last = br.bits(1)?;
        match br.bits(2)? {
            0 => {
                // 存储块：对齐到字节边界
                br.bitbuf = 0;
                br.bitcnt = 0;
                let len = br.bits(16)? as usize;
                let _nlen = br.bits(16)?;
                for _ in 0..len {
                    out.push(br.bits(8)? as u8);
                }
            }
            1 => {
                let (lit, dist) = fixed_tables();
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            2 => {
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let hlit = br.bits(5)? as usize + 257;
                let hdist = br.bits(5)? as usize + 1;
                let hclen = br.bits(4)? as usize + 4;
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[ORDER[i]] = br.bits(3)? as u8;
                }
                let cl = Huff::new(&cl_lens)?;
                let mut lens: Vec<u8> = Vec::with_capacity(hlit + hdist);
                while lens.len() < hlit + hdist {
                    match cl.decode(&mut br)? {
                        sym @ 0..=15 => lens.push(sym as u8),
                        16 => {
                            let prev = *lens.last()?;
                            let repeat = 3 + br.bits(2)? as usize;
                            for _ in 0..repeat {
                                lens.push(prev);
                            }
                        }
                        17 => {
                            let repeat = 3 + br.bits(3)? as usize;
                            for _ in 0..repeat {
                                lens.push(0);
                            }
                        }
                        18 => {
                            let repeat = 11 + br.bits(7)? as usize;
                            for _ in 0..repeat {
                                lens.push(0);
                            }
                        }
                        _ => return None,
                    }
                }
                if lens.len() != hlit + hdist {
                    return None;
                }
                let lit = Huff::new(&lens[..hlit])?;
                let dist = Huff::new(&lens[hlit..])?;
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            _ => return None,
        }
        if last == 1 {
            break;
        }
    }
    Some(out)
}

fn sym_u8(v: u16) -> u8 {
    v as u8
}

/// zlib 包装（2 字节头 + adler32 尾）。
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 6 || data[0] & 0x0F != 8 {
        return None;
    }
    inflate_raw(&data[2..data.len() - 4])
}

// ---------------------------------------------------------------------------
// 二进制 XML
//
// 块结构：header(8) + lineNumber(4) + comment(4) = hsize(16)，
// 扩展区从 +16 开始；START_ELEMENT(0x0102) 的属性数组在
// ext 起点 + attributeStart 处，每条 20 字节：ns(4) name(4) raw(4) + Res_value(8)。
// ---------------------------------------------------------------------------

pub struct XmlElement {
    pub name: String,
    /// (属性名, TypedValue 类型, data)
    pub attrs: Vec<(String, u8, u32)>,
}

pub enum XmlToken {
    Start(XmlElement),
    End,
}

fn read_pool16(data: &[u8], p: usize) -> (usize, String) {
    let n = u16::from_le_bytes([data[p], data[p + 1]]) as usize;
    if n & 0x8000 != 0 {
        let hi = u16::from_le_bytes([data[p + 2], data[p + 3]]) as usize;
        let len = ((n & 0x7FFF) << 16) | hi;
        let mut units = Vec::with_capacity(len);
        for c in data[p + 4..p + 4 + len * 2].chunks_exact(2) {
            units.push(u16::from_le_bytes([c[0], c[1]]));
        }
        (4 + len * 2, String::from_utf16_lossy(&units))
    } else {
        let mut units = Vec::with_capacity(n);
        for c in data[p + 2..p + 2 + n * 2].chunks_exact(2) {
            units.push(u16::from_le_bytes([c[0], c[1]]));
        }
        (2 + n * 2, String::from_utf16_lossy(&units))
    }
}

fn read_pool8(data: &[u8], p: usize) -> (usize, String) {
    let mut q = p;
    let mut n = data[q] as usize;
    q += if n & 0x80 != 0 { 2 } else { 1 };
    if n & 0x80 != 0 {
        n = ((n & 0x7F) << 8) | data[q - 1] as usize;
    }
    let mut blen = data[q] as usize;
    q += if blen & 0x80 != 0 { 2 } else { 1 };
    if blen & 0x80 != 0 {
        blen = ((blen & 0x7F) << 8) | data[q - 1] as usize;
    }
    (
        q - p + blen,
        String::from_utf8_lossy(&data[q..q + blen]).into_owned(),
    )
}

fn read_string_pool(data: &[u8], off: usize) -> Option<Vec<String>> {
    if off + 28 > data.len() {
        return None;
    }
    let count = u32::from_le_bytes(data[off + 8..off + 12].try_into().ok()?) as usize;
    let flags = u32::from_le_bytes(data[off + 16..off + 20].try_into().ok()?);
    let strings_start = u32::from_le_bytes(data[off + 20..off + 24].try_into().ok()?) as usize;
    let utf8 = flags & 0x100 != 0;
    let mut out = Vec::with_capacity(count.min(1 << 20));
    for i in 0..count {
        let o = u32::from_le_bytes(
            data[off + 28 + i * 4..off + 28 + i * 4 + 4]
                .try_into()
                .ok()?,
        ) as usize;
        let p = off + strings_start + o;
        if p + 2 > data.len() {
            out.push(String::new());
            continue;
        }
        out.push(if utf8 {
            read_pool8(data, p).1
        } else {
            read_pool16(data, p).1
        });
    }
    Some(out)
}

/// 二进制 XML → (字符串池, 令牌流)。
fn parse_bxml(data: &[u8]) -> Option<(Vec<String>, Vec<XmlToken>)> {
    if data.len() < 8 {
        return None;
    }
    let size = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    let mut off = 8usize;
    let mut strings: Vec<String> = Vec::new();
    let mut tokens = Vec::new();
    while off + 16 <= size.min(data.len()) {
        let ctype = u16::from_le_bytes(data[off..off + 2].try_into().ok()?);
        let csize = u32::from_le_bytes(data[off + 4..off + 8].try_into().ok()?) as usize;
        if csize == 0 || off + csize > data.len() {
            break;
        }
        match ctype {
            0x0001 => strings = read_string_pool(data, off).unwrap_or_default(),
            0x0102 | 0x0103 => {
                let is_start = ctype == 0x0102;
                if off + 16 + 14 > data.len() {
                    break;
                }
                let name_idx = u32::from_le_bytes(data[off + 20..off + 24].try_into().ok()?);
                let name = strings
                    .get(name_idx as usize)
                    .cloned()
                    .unwrap_or_else(|| "?".into());
                if is_start {
                    let attr_start =
                        u16::from_le_bytes(data[off + 24..off + 26].try_into().ok()?) as usize;
                    let attr_size =
                        u16::from_le_bytes(data[off + 26..off + 28].try_into().ok()?) as usize;
                    let attr_count =
                        u16::from_le_bytes(data[off + 28..off + 30].try_into().ok()?) as usize;
                    let mut attrs = Vec::with_capacity(attr_count);
                    if attr_size >= 20
                        && attr_start >= 20
                        && off + 16 + attr_start + attr_count * attr_size <= data.len()
                    {
                        for i in 0..attr_count {
                            let a = off + 16 + attr_start + i * attr_size;
                            let aname = u32::from_le_bytes(data[a + 4..a + 8].try_into().ok()?);
                            // Res_value: size(2) res0(1) dataType(1) data(4)，从 a+12 起
                            let dtype = data[a + 15];
                            let adata = u32::from_le_bytes(data[a + 16..a + 20].try_into().ok()?);
                            attrs.push((
                                strings
                                    .get(aname as usize)
                                    .cloned()
                                    .unwrap_or_else(|| "?".into()),
                                dtype,
                                adata,
                            ));
                        }
                    }
                    tokens.push(XmlToken::Start(XmlElement { name, attrs }));
                } else {
                    tokens.push(XmlToken::End);
                }
            }
            _ => {}
        }
        off += csize;
    }
    Some((strings, tokens))
}

impl XmlElement {
    fn attr(&self, name: &str) -> Option<(u8, u32)> {
        self.attrs
            .iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, t, d)| (*t, *d))
    }

    fn str_attr<'a>(&self, name: &str, strings: &'a [String]) -> Option<&'a str> {
        let (t, d) = self.attr(name)?;
        if t != 0x03 {
            return None;
        }
        strings.get(d as usize).map(|s| s.as_str())
    }
}

// ---------------------------------------------------------------------------
// resources.arsc
// ---------------------------------------------------------------------------

struct Arsc {
    /// resid -> [(density, dtype, data)]
    entries: HashMap<u32, Vec<(u16, u8, u32)>>,
    strings: Vec<String>,
}

fn parse_arsc(data: &[u8]) -> Option<Arsc> {
    if data.len() < 12 {
        return None;
    }
    let mut strings = Vec::new();
    let mut entries: HashMap<u32, Vec<(u16, u8, u32)>> = HashMap::new();
    let mut off = 12usize;
    while off + 8 <= data.len() {
        let ctype = u16::from_le_bytes(data[off..off + 2].try_into().ok()?);
        let csize = u32::from_le_bytes(data[off + 4..off + 8].try_into().ok()?) as usize;
        if csize == 0 || off + csize > data.len() {
            break;
        }
        if ctype == 0x0001 {
            strings = read_string_pool(data, off).unwrap_or_default();
        } else if ctype == 0x0200 {
            parse_package_chunk(data, off, csize, &mut entries);
        }
        off += csize;
    }
    Some(Arsc { entries, strings })
}

fn parse_package_chunk(
    data: &[u8],
    base: usize,
    csize: usize,
    entries: &mut HashMap<u32, Vec<(u16, u8, u32)>>,
) {
    if base + 12 > data.len() {
        return;
    }
    let pkg_id = u32::from_le_bytes(data[base + 8..base + 12].try_into().unwrap_or([0; 4]));
    let end = base + csize;
    // 子块从包头的 headerSize 开始（经典 aapt2 是 284/288，别写死，读块头）
    let pkg_header =
        u16::from_le_bytes(data[base + 2..base + 4].try_into().unwrap_or([0; 2])) as usize;
    if pkg_header < 12 || base + pkg_header > end {
        return;
    }
    let mut off = base + pkg_header;
    while off + 8 <= end {
        let ctype = u16::from_le_bytes(data[off..off + 2].try_into().unwrap_or([0; 2]));
        let chsize =
            u16::from_le_bytes(data[off + 2..off + 4].try_into().unwrap_or([0; 2])) as usize;
        let chunk_size =
            u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap_or([0; 4])) as usize;
        if chunk_size == 0 || off + chunk_size > end {
            break;
        }
        if ctype == 0x0201 && chsize >= 20 {
            // TYPE 块：id(1) flags(1) reserved(2) entryCount(4) entriesStart(4) config(...)
            let tid = data[off + 8];
            let tflags = data[off + 9];
            let entry_count =
                u32::from_le_bytes(data[off + 12..off + 16].try_into().unwrap_or([0; 4])) as usize;
            let entries_start =
                u32::from_le_bytes(data[off + 16..off + 20].try_into().unwrap_or([0; 4])) as usize;
            // 密度在 ResTable_config 偏移 14（uint16）
            let density = u16::from_le_bytes(
                data[off + 16 + 14..off + 16 + 16]
                    .try_into()
                    .unwrap_or([0; 2]),
            );
            let offsets_off = off + chsize;
            let entries_abs = off + entries_start;
            let width: usize = if tflags & 0x02 != 0 { 2 } else { 4 };
            if entries_abs < end
                && offsets_off + entry_count * width <= end
                && entries_abs <= data.len()
            {
                for i in 0..entry_count {
                    let raw = if width == 2 {
                        u16::from_le_bytes(
                            data[offsets_off + i * 2..offsets_off + i * 2 + 2]
                                .try_into()
                                .unwrap_or([0; 2]),
                        ) as usize
                    } else {
                        u32::from_le_bytes(
                            data[offsets_off + i * 4..offsets_off + i * 4 + 4]
                                .try_into()
                                .unwrap_or([0; 4]),
                        ) as usize
                    };
                    if raw == 0xFFFF || raw == 0xFFFFFFFF {
                        continue;
                    }
                    let ep = entries_abs + raw;
                    if ep + 16 > data.len() {
                        continue;
                    }
                    let eflags =
                        u16::from_le_bytes(data[ep + 2..ep + 4].try_into().unwrap_or([0; 2]));
                    if eflags & 0x0001 != 0 {
                        continue; // 复杂值
                    }
                    let dtype = data[ep + 11];
                    let adata =
                        u32::from_le_bytes(data[ep + 12..ep + 16].try_into().unwrap_or([0; 4]));
                    let resid = (pkg_id << 24) | ((tid as u32) << 16) | i as u32;
                    entries
                        .entry(resid)
                        .or_default()
                        .push((density, dtype, adata));
                }
            }
        }
        off += chunk_size;
    }
}

impl Arsc {
    /// 按最高密度挑一个字符串值（资源文件路径）。
    fn string_value(&self, resid: u32) -> Option<&str> {
        let vals = self.entries.get(&resid)?;
        let best = vals
            .iter()
            .filter(|(_, t, d)| *t == 0x03 && (*d as usize) < self.strings.len())
            .max_by_key(|(den, _, _)| if *den < 0xFF00 { *den } else { 0 })?;
        self.strings.get(best.2 as usize).map(|s| s.as_str())
    }

    /// 颜色值（ARGB）。
    fn color_value(&self, resid: u32) -> Option<u32> {
        let vals = self.entries.get(&resid)?;
        vals.iter()
            .find(|(_, t, _)| (0x1C..=0x1F).contains(t))
            .map(|(_, _, d)| *d)
    }
}

// ---------------------------------------------------------------------------
// 数值与颜色
// ---------------------------------------------------------------------------

/// TypedValue.complexToFloat（dp/sp 尺寸）：data>>8 是尾数，>>4 & 3 选倍率。
fn complex_dimen(data: u32) -> f32 {
    const RADIX_MULTS: [f32; 4] = [0.003_906_25, 0.015_625, 0.062_5, 0.25];
    ((data >> 8) as f32) * RADIX_MULTS[((data >> 4) & 0x3) as usize]
}

fn fmt_f(v: f32) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "0".into()
    }
}

fn argb_css(argb: u32) -> (String, f32) {
    let a = ((argb >> 24) & 0xFF) as f32 / 255.0;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    (format!("#{r:02x}{g:02x}{b:02x}"), a)
}

fn esc_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------------------
// PNG 解码 / 合成 / 编码（够用就好：8bit、非隔行、彩色类型 0/2/3/4/6）
//
// 自适应图标的前景是位图时，不能靠 SVG 的 <image> 内嵌 —— Chromium 在
// <img> 场景下不给 SVG 加载嵌套资源，整张图直接废掉。所以在服务端把
// 背景色和前景合成好、缩到 96x96 输出一张普通 PNG。
// ---------------------------------------------------------------------------

struct PngImage {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

fn png_decode(data: &[u8]) -> Option<PngImage> {
    if data.len() < 57 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut off = 8usize;
    let (mut width, mut height) = (0usize, 0usize);
    let (mut color_type, mut bit_depth, mut interlace) = (0u8, 0u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    while off + 8 <= data.len() {
        let len = u32::from_le_bytes(data[off..off + 4].try_into().ok()?) as usize;
        let ctype = &data[off + 4..off + 8];
        let body = data.get(off + 8..off + 8 + len)?;
        match ctype {
            b"IHDR" => {
                width = u32::from_be_bytes(body[0..4].try_into().ok()?) as usize;
                height = u32::from_be_bytes(body[4..8].try_into().ok()?) as usize;
                bit_depth = body[8];
                color_type = body[9];
                interlace = body[12];
            }
            b"PLTE" => {
                palette = body.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
            }
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        off += 12 + len;
    }
    if width == 0 || height == 0 || bit_depth != 8 || interlace != 0 || idat.is_empty() {
        return None;
    }
    let channels = match color_type {
        0 => 1usize,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let raw = inflate(&idat)?;
    let stride = width * channels;
    if raw.len() < height * (stride + 1) {
        return None;
    }
    // 还原滤波
    let mut rows: Vec<Vec<u8>> = Vec::with_capacity(height);
    let mut prev: Vec<u8> = vec![0u8; stride];
    let mut pos = 0usize;
    for _y in 0..height {
        let filter = raw[pos];
        pos += 1;
        let mut row = raw[pos..pos + stride].to_vec();
        pos += stride;
        match filter {
            0 => {}
            1 => {
                for x in channels..stride {
                    row[x] = row[x].wrapping_add(row[x - channels]);
                }
            }
            2 => {
                for x in 0..stride {
                    row[x] = row[x].wrapping_add(prev[x]);
                }
            }
            3 => {
                for x in 0..stride {
                    let a = if x >= channels {
                        row[x - channels] as u16
                    } else {
                        0
                    };
                    let b = prev[x] as u16;
                    row[x] = row[x].wrapping_add(((a + b) / 2) as u8);
                }
            }
            4 => {
                for x in 0..stride {
                    let a = if x >= channels {
                        row[x - channels] as i32
                    } else {
                        0
                    };
                    let b = prev[x] as i32;
                    let c = if x >= channels {
                        prev[x - channels] as i32
                    } else {
                        0
                    };
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    let pred = if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    } as u8;
                    row[x] = row[x].wrapping_add(pred);
                }
            }
            _ => return None,
        }
        rows.push(row.clone());
        prev = row;
    }
    // 展开成 RGBA
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let i = (y * width + x) * 4;
            let row = &rows[y];
            match color_type {
                6 => rgba[i..i + 4].copy_from_slice(&row[x * 4..x * 4 + 4]),
                2 => {
                    rgba[i] = row[x * 3];
                    rgba[i + 1] = row[x * 3 + 1];
                    rgba[i + 2] = row[x * 3 + 2];
                    rgba[i + 3] = 255;
                }
                0 => {
                    let g = row[x];
                    rgba[i] = g;
                    rgba[i + 1] = g;
                    rgba[i + 2] = g;
                    rgba[i + 3] = 255;
                }
                4 => {
                    rgba[i] = row[x * 2];
                    rgba[i + 1] = row[x * 2];
                    rgba[i + 2] = row[x * 2];
                    rgba[i + 3] = row[x * 2 + 1];
                }
                3 => {
                    let idx = row[x] as usize;
                    let p = palette.get(idx)?;
                    rgba[i] = p[0];
                    rgba[i + 1] = p[1];
                    rgba[i + 2] = p[2];
                    rgba[i + 3] = trns.get(idx).copied().unwrap_or(255);
                }
                _ => return None,
            }
        }
    }
    Some(PngImage {
        width,
        height,
        rgba,
    })
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(body);
    let mut crc_data = Vec::with_capacity(4 + body.len());
    crc_data.extend_from_slice(ctype);
    crc_data.extend_from_slice(body);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// RGBA → PNG（zlib 用存储块，不压缩；上游先缩到 96px，体积可控）。
fn png_encode(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(height * (width * 4 + 1));
    for y in 0..height {
        raw.push(0); // filter: none
        raw.extend_from_slice(&rgba[y * width * 4..(y + 1) * width * 4]);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut pos = 0usize;
    loop {
        let take = (raw.len() - pos).min(65535);
        let last = pos + take >= raw.len();
        zlib.push(if last { 1 } else { 0 });
        zlib.extend_from_slice(&(take as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(take as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + take]);
        pos += take;
        if last {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &zlib);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

/// 盒式降采样（面积平均，透明度也一起平均）。
fn downscale_rgba(src: &PngImage, tw: usize, th: usize) -> Vec<u8> {
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let sy0 = ty * src.height / th;
        let sy1 = ((ty + 1) * src.height / th).max(sy0 + 1);
        for tx in 0..tw {
            let sx0 = tx * src.width / tw;
            let sx1 = ((tx + 1) * src.width / tw).max(sx0 + 1);
            let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
            let mut n = 0u64;
            for sy in sy0..sy1.min(src.height) {
                for sx in sx0..sx1.min(src.width) {
                    let i = (sy * src.width + sx) * 4;
                    r += src.rgba[i] as u64;
                    g += src.rgba[i + 1] as u64;
                    b += src.rgba[i + 2] as u64;
                    a += src.rgba[i + 3] as u64;
                    n += 1;
                }
            }
            if n > 0 {
                let i = (ty * tw + tx) * 4;
                out[i] = (r / n) as u8;
                out[i + 1] = (g / n) as u8;
                out[i + 2] = (b / n) as u8;
                out[i + 3] = (a / n) as u8;
            }
        }
    }
    out
}

/// 前景位图（可选背景色）→ 96x96 PNG。
fn composite_icon_png(fg: &[u8], bg: Option<u32>) -> Option<Vec<u8>> {
    let img = png_decode(fg)?;
    let mut canvas = img.rgba.clone();
    if let Some(argb) = bg {
        let (r, g, b, a) = (
            ((argb >> 16) & 0xFF) as f32 / 255.0,
            ((argb >> 8) & 0xFF) as f32 / 255.0,
            (argb & 0xFF) as f32 / 255.0,
            ((argb >> 24) & 0xFF) as f32 / 255.0,
        );
        for px in canvas.chunks_exact_mut(4) {
            let fa = px[3] as f32 / 255.0 * a;
            px[0] = (px[0] as f32 * fa + r * 255.0 * (1.0 - fa)) as u8;
            px[1] = (px[1] as f32 * fa + g * 255.0 * (1.0 - fa)) as u8;
            px[2] = (px[2] as f32 * fa + b * 255.0 * (1.0 - fa)) as u8;
            px[3] = 255;
        }
    }
    let side = 96usize;
    let small = downscale_rgba(
        &PngImage {
            width: img.width,
            height: img.height,
            rgba: canvas,
        },
        side,
        side,
    );
    Some(png_encode(side, side, &small))
}

// ---------------------------------------------------------------------------
// 矢量 drawable -> SVG
// ---------------------------------------------------------------------------

/// 属性取数值：float / dimension / 整数。
fn num_attr(el: &XmlElement, name: &str, strings: &[String]) -> Option<f32> {
    let (t, d) = el.attr(name)?;
    Some(match t {
        0x03 => strings.get(d as usize)?.parse().ok()?, // 少数写法是字符串数字
        0x04 => f32::from_bits(d),
        0x05 | 0x06 => complex_dimen(d),
        0x10 => d as i32 as f32,
        0x11 => d as f32,
        _ => return None,
    })
}

/// 填充/描边颜色：直接 ARGB 或 @color 引用。返回 (css 颜色, alpha)。
fn color_attr(el: &XmlElement, name: &str, arsc: &Arsc) -> Option<(String, f32)> {
    let (t, d) = el.attr(name)?;
    let argb = match t {
        0x1C..=0x1F => d,
        0x01 => arsc.color_value(d)?,
        _ => return None,
    };
    Some(argb_css(argb))
}

/// vector drawable → `<svg width=108 height=108 viewBox=…>内容</svg>`。
fn vector_to_svg(data: &[u8], arsc: &Arsc) -> Option<String> {
    let (strings, tokens) = parse_bxml(data)?;
    let root = tokens.iter().find_map(|t| match t {
        XmlToken::Start(e) if e.name == "vector" => Some(e),
        _ => None,
    })?;
    let vw = num_attr(root, "viewportWidth", &strings).unwrap_or(24.0);
    let vh = num_attr(root, "viewportHeight", &strings).unwrap_or(vw);

    let mut body = String::new();
    // 栈里记「这个元素开没开过标签」，End 时按需补 </g>。
    let mut open_stack: Vec<bool> = Vec::new();
    for token in &tokens {
        match token {
            XmlToken::Start(el) => match el.name.as_str() {
                "vector" => open_stack.push(false),
                "group" => {
                    let mut t = String::new();
                    let px = num_attr(el, "pivotX", &strings).unwrap_or(0.0);
                    let py = num_attr(el, "pivotY", &strings).unwrap_or(0.0);
                    let rot = num_attr(el, "rotation", &strings).unwrap_or(0.0);
                    let sx = num_attr(el, "scaleX", &strings).unwrap_or(1.0);
                    let sy = num_attr(el, "scaleY", &strings).unwrap_or(1.0);
                    if px != 0.0 || py != 0.0 {
                        t.push_str(&format!("translate({} {}) ", fmt_f(px), fmt_f(py)));
                    }
                    if rot != 0.0 {
                        t.push_str(&format!("rotate({}) ", fmt_f(rot)));
                    }
                    if sx != 1.0 || sy != 1.0 {
                        t.push_str(&format!("scale({} {}) ", fmt_f(sx), fmt_f(sy)));
                    }
                    if px != 0.0 || py != 0.0 {
                        t.push_str(&format!("translate({} {}) ", fmt_f(-px), fmt_f(-py)));
                    }
                    let tx = num_attr(el, "translateX", &strings).unwrap_or(0.0);
                    let ty = num_attr(el, "translateY", &strings).unwrap_or(0.0);
                    if tx != 0.0 || ty != 0.0 {
                        t.push_str(&format!("translate({} {}) ", fmt_f(tx), fmt_f(ty)));
                    }
                    if t.is_empty() {
                        body.push_str("<g>");
                    } else {
                        body.push_str(&format!("<g transform=\"{}\">", t.trim_end()));
                    }
                    open_stack.push(true);
                }
                "path" => {
                    body.push_str(&path_tag(el, &strings, arsc));
                    open_stack.push(false);
                }
                _ => open_stack.push(false),
            },
            XmlToken::End => {
                if open_stack.pop() == Some(true) {
                    body.push_str("</g>");
                }
            }
        }
    }
    Some(format!(
        // xmlns 必须带：这份 svg 可能独立当 <img> 用，没命名空间浏览器直接拒渲染
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"108\" height=\"108\" viewBox=\"0 0 {} {}\">{body}</svg>",
        fmt_f(vw),
        fmt_f(vh)
    ))
}

fn path_tag(el: &XmlElement, strings: &[String], arsc: &Arsc) -> String {
    let mut s = String::from("<path");
    if let Some(d) = el.str_attr("pathData", strings) {
        s.push_str(&format!(" d=\"{}\"", esc_attr(d)));
    }
    if let Some((css, mut alpha)) = color_attr(el, "fillColor", arsc) {
        if let Some(a) = num_attr(el, "fillAlpha", strings) {
            alpha *= a.clamp(0.0, 1.0);
        }
        s.push_str(&format!(" fill=\"{css}\""));
        if alpha < 1.0 {
            s.push_str(&format!(" fill-opacity=\"{:.3}\"", alpha.clamp(0.0, 1.0)));
        }
    } else {
        s.push_str(" fill=\"none\"");
    }
    if el.str_attr("fillType", strings) == Some("evenOdd") {
        s.push_str(" fill-rule=\"evenodd\"");
    }
    if let Some((css, mut alpha)) = color_attr(el, "strokeColor", arsc) {
        if let Some(a) = num_attr(el, "strokeAlpha", strings) {
            alpha *= a.clamp(0.0, 1.0);
        }
        s.push_str(&format!(" stroke=\"{css}\""));
        if alpha < 1.0 {
            s.push_str(&format!(" stroke-opacity=\"{:.3}\"", alpha.clamp(0.0, 1.0)));
        }
        if let Some(w) = num_attr(el, "strokeWidth", strings) {
            s.push_str(&format!(" stroke-width=\"{}\"", fmt_f(w)));
        }
        let cap = el.str_attr("strokeLineCap", strings).unwrap_or("");
        match cap {
            "round" => s.push_str(" stroke-linecap=\"round\""),
            "square" => s.push_str(" stroke-linecap=\"square\""),
            _ => {}
        }
    }
    s.push_str("/>");
    s
}

/// 递归解析一个 drawable 资源引用：位图 / 矢量 / layer-list / 颜色。
/// layer-list（自适应图标外常见的 inset 包装）按 item 顺序叠成 SVG。
fn resolve_layer(apk: &mut ApkFile, arsc: &Arsc, resid: u32, depth: u32) -> Layer {
    if depth > 4 {
        return Layer::None;
    }
    let Some(path) = arsc.string_value(resid) else {
        return arsc
            .color_value(resid)
            .map(Layer::Color)
            .unwrap_or(Layer::None);
    };
    let path = path.to_string();
    if let Some(ext) = ext_of(&path) {
        let Some(data) = apk.read(&path) else {
            return Layer::None;
        };
        return Layer::Image {
            data,
            mime: mime_of(ext),
            ext,
        };
    }
    if !path.ends_with(".xml") {
        return Layer::None;
    }
    let Some(data) = apk.read(&path) else {
        return Layer::None;
    };
    let Some((_, tokens)) = parse_bxml(&data) else {
        return Layer::None;
    };
    let root = tokens.iter().find_map(|t| match t {
        XmlToken::Start(e) => Some(e.name.as_str()),
        _ => None,
    });
    match root {
        Some("vector") => match vector_to_svg(&data, arsc) {
            Some(svg) => Layer::Vector(svg),
            None => Layer::None,
        },
        Some("layer-list") => layer_list_to_svg(apk, arsc, &tokens, depth),
        _ => Layer::None,
    }
}

/// layer-list：把每个 item 的 drawable 解出来按顺序叠放（item 的
/// left/top/right/bottom inset 用嵌套 svg 的定位近似）。
fn layer_list_to_svg(apk: &mut ApkFile, arsc: &Arsc, tokens: &[XmlToken], depth: u32) -> Layer {
    let mut body = String::new();
    let mut vector_items = 0usize;
    let mut first_image: Option<Layer> = None;
    for token in tokens {
        let XmlToken::Start(el) = token else {
            continue;
        };
        if el.name != "item" {
            continue;
        }
        let Some((0x01, resid)) = el.attr("drawable") else {
            continue;
        };
        let (left, top, right, bottom) = (
            num_attr(el, "left", &Vec::new()).unwrap_or(0.0),
            num_attr(el, "top", &Vec::new()).unwrap_or(0.0),
            num_attr(el, "right", &Vec::new()).unwrap_or(0.0),
            num_attr(el, "bottom", &Vec::new()).unwrap_or(0.0),
        );
        match resolve_layer(apk, arsc, resid, depth + 1) {
            Layer::Vector(inner) => {
                let (x, y) = (fmt_f(left), fmt_f(top));
                let w = fmt_f((108.0 - left - right).max(1.0));
                let h = fmt_f((108.0 - top - bottom).max(1.0));
                body.push_str(&format!(
                    "<svg x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 108 108\">{inner}</svg>"
                ));
                vector_items += 1;
            }
            Layer::Color(c) => {
                let (css, _a) = argb_css(c);
                body.push_str(&format!(
                    "<rect x=\"0\" y=\"0\" width=\"108\" height=\"108\" fill=\"{css}\"/>"
                ));
                vector_items += 1;
            }
            Layer::Image { .. } => {
                if first_image.is_none() {
                    first_image = Some(Layer::Image {
                        data: match resolve_layer(apk, arsc, resid, depth + 1) {
                            Layer::Image { data, mime, ext } => {
                                let _ = (mime, ext);
                                data
                            }
                            _ => continue,
                        },
                        mime: "image/png",
                        ext: "png",
                    });
                }
            }
            Layer::None => {}
        }
    }
    if vector_items > 0 {
        return Layer::Vector(format!(
            "<svg width=\"108\" height=\"108\" viewBox=\"0 0 108 108\">{body}</svg>"
        ));
    }
    first_image.unwrap_or(Layer::None)
}

// ---------------------------------------------------------------------------
// 图标提取主流程
// ---------------------------------------------------------------------------

pub struct IconAsset {
    pub data: Vec<u8>,
    /// "svg" | "png" | "webp"
    pub ext: &'static str,
}

enum Layer {
    Vector(String),
    Image {
        data: Vec<u8>,
        mime: &'static str,
        ext: &'static str,
    },
    Color(u32),
    None,
}

fn ext_of(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        Some("png")
    } else if lower.ends_with(".webp") {
        Some("webp")
    } else {
        None
    }
}

fn mime_of(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// 读一个资源引用指向的文件（可能还是 xml）。
fn read_resource_path(apk: &mut ApkFile, arsc: &Arsc, resid: u32) -> Option<(String, Vec<u8>)> {
    let path = arsc.string_value(resid)?.to_string();
    let data = apk.read(&path)?;
    Some((path, data))
}

/// 主入口：从一个 APK 里把启动图标掏出来。
pub fn extract_from_apk(apk_path: &Path) -> Option<IconAsset> {
    let mut apk = ApkFile::open(apk_path)?;
    let manifest = apk.read("AndroidManifest.xml")?;
    let arsc_data = apk.read("resources.arsc")?;
    let arsc = parse_arsc(&arsc_data)?;

    let (strings, tokens) = parse_bxml(&manifest)?;
    let app = tokens.iter().find_map(|t| match t {
        XmlToken::Start(e) if e.name == "application" => Some(e),
        _ => None,
    })?;
    let (t, d) = app.attr("icon")?;
    if t != 0x01 {
        return None; // 图标得是资源引用
    }
    let icon_path = arsc.string_value(d)?.to_string();

    // 直接就是位图：原样透传
    if let Some(ext) = ext_of(&icon_path) {
        let data = apk.read(&icon_path)?;
        return Some(IconAsset { data, ext });
    }

    // xml：自适应图标或裸矢量
    let xml = apk.read(&icon_path)?;
    let (mut fg, mut bg) = (Layer::None, Layer::None);
    if let Some((_, vtokens)) = parse_bxml(&xml) {
        for token in &vtokens {
            if let XmlToken::Start(el) = token {
                if el.name != "foreground" && el.name != "background" {
                    continue;
                }
                let Some((0x01, resid)) = el.attr("drawable") else {
                    continue;
                };
                let layer = resolve_layer(&mut apk, &arsc, resid, 0);
                if el.name == "foreground" {
                    fg = layer;
                } else {
                    bg = layer;
                }
            }
        }
    }

    // 前景是裸矢量（manifest 直接指向 vector drawable）
    if matches!(fg, Layer::None) {
        if let Some(svg) = vector_to_svg(&xml, &arsc) {
            return Some(IconAsset {
                data: svg.into_bytes(),
                ext: "svg",
            });
        }
    }
    if matches!(fg, Layer::None) {
        return None;
    }

    // 位图前景：在服务端合成背景 + 缩放，输出普通 PNG。
    // （SVG 的 <image> 嵌 data URI 在 <img> 场景被 Chromium 拒渲染，不能用。）
    if let Layer::Image { data, ext, .. } = &fg {
        let bg_color = match &bg {
            Layer::Color(c) if *c & 0xFF00_0000 != 0 => Some(*c),
            _ => None,
        };
        if let Some(png) = composite_icon_png(data, bg_color) {
            return Some(IconAsset {
                data: png,
                ext: "png",
            });
        }
        // 解码失败（webp 之类）：透传原图，背景色就顾不上了
        return Some(IconAsset {
            data: data.clone(),
            ext,
        });
    }

    // 矢量前景：SVG 组装，viewBox 裁到 72dp 安全区（108dp 画布居中 18..90），
    // 图标显得更大
    let mut svg = String::from(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"18 18 72 72\" width=\"96\" height=\"96\">",
    );
    match &bg {
        Layer::Color(c) if *c & 0xFF00_0000 != 0 => {
            let (css, _a) = argb_css(*c);
            svg.push_str(&format!(
                "<rect x=\"0\" y=\"0\" width=\"108\" height=\"108\" fill=\"{css}\"/>"
            ));
        }
        Layer::Vector(inner) => svg.push_str(inner),
        _ => {}
    }
    match &fg {
        Layer::Vector(inner) => svg.push_str(inner),
        Layer::Color(c) => {
            let (css, _a) = argb_css(*c);
            svg.push_str(&format!(
                "<rect x=\"0\" y=\"0\" width=\"108\" height=\"108\" fill=\"{css}\"/>"
            ));
        }
        _ => {}
    }
    svg.push_str("</svg>");
    Some(IconAsset {
        data: svg.into_bytes(),
        ext: "svg",
    })
}
