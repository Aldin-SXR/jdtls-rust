//! The `IMavenArtifactIdentifier`s of jdt.ls' `MavenSourceDownloader`:
//! `MavenPropertiesIdentifier` (the `pom.properties` inside a jar) and
//! `MavenCentralIdentifier` (the jar's SHA-1 through the Maven Central search).

use super::source_discovery::ArtifactKey;
use std::path::Path;
use std::time::Duration;

/// `MavenCentralIdentifier.SHA1_SEARCH_QUERY`.
const SHA1_SEARCH_QUERY: &str =
    "https://search.maven.org/solrsearch/select?q=1:%22{0}%22&rows=1&wt=json";

/// `MavenCentralIdentifier.identify`: the artifact Maven Central lists for the
/// SHA-1 of `file`.
pub fn identify_by_maven_central(file: &Path) -> Option<ArtifactKey> {
    if !file.is_file() {
        return None;
    }
    let sha1 = sha1_hex(&std::fs::read(file).ok()?);
    // `java.lsp.mavensearch.timeout` (seconds, 10 by default).
    let seconds = std::env::var("JDTLS_RUST_MAVEN_SEARCH_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(10);
    let body = super::download::get_with_timeout(
        &SHA1_SEARCH_QUERY.replace("{0}", &sha1),
        Duration::from_secs(seconds),
    )?;
    extract_key(&serde_json::from_slice::<serde_json::Value>(&body).ok()?)
}

/// Identify a renamed copy of a cached artifact without depending on Maven
/// Central's search service. A repository checksum is only a candidate; verify
/// the bytes before using its coordinates.
pub fn identify_by_local_checksum(file: &Path, repository: &Path) -> Option<ArtifactKey> {
    let bytes = std::fs::read(file).ok()?;
    let digest = sha1_hex(&bytes);
    for entry in walkdir::WalkDir::new(repository)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if !entry.file_type().is_file() || !path.to_string_lossy().ends_with(".jar.sha1") {
            continue;
        }
        let Ok(checksum) = std::fs::read_to_string(path) else {
            continue;
        };
        if !checksum
            .split_whitespace()
            .next()
            .is_some_and(|value| value.eq_ignore_ascii_case(&digest))
        {
            continue;
        }
        let artifact = path.with_extension("");
        if !std::fs::metadata(&artifact).is_ok_and(|metadata| metadata.len() == bytes.len() as u64)
        {
            continue;
        }
        let Ok(candidate) = std::fs::read(&artifact) else {
            continue;
        };
        if candidate != bytes {
            continue;
        }
        if let Some(key) =
            super::source_discovery::identify_in_local_repository(&artifact, repository)
        {
            return Some(key);
        }
    }
    None
}

/// `MavenCentralIdentifier.extractKey`.
fn extract_key(model: &serde_json::Value) -> Option<ArtifactKey> {
    let response = model.get("response")?;
    if response.get("numFound")?.as_i64()? <= 0 {
        return None;
    }
    for doc in response.get("docs")?.as_array()? {
        let (a, g, v) = (
            doc.get("a")?.as_str()?,
            doc.get("g")?.as_str()?,
            doc.get("v")?.as_str()?,
        );
        return Some(ArtifactKey {
            group: g.to_owned(),
            artifact: a.to_owned(),
            version: v.to_owned(),
        });
    }
    None
}

/// `MavenPropertiesIdentifier.identify`: the `pom.properties` below
/// `META-INF/maven` (for shaded jars, the one matching the file name wins).
pub fn identify_by_pom_properties(file: &Path) -> Option<ArtifactKey> {
    if !file.is_file() {
        return None;
    }
    let zip = Zip::open(file)?;
    if !zip
        .entries
        .iter()
        .any(|e| e.name == "META-INF/maven" || e.name.starts_with("META-INF/maven/"))
    {
        return None;
    }
    let jar_name = file.to_string_lossy().into_owned();
    let mut artifact: Option<ArtifactKey> = None;
    for entry in &zip.entries {
        if !(entry.name.ends_with("pom.properties") && entry.name.starts_with("META-INF/maven")) {
            continue;
        }
        let Some(text) = zip.read(entry) else {
            continue;
        };
        let props = parse_properties(&String::from_utf8_lossy(&text));
        let (Some(g), Some(a), Some(v)) = (
            props.get("groupId"),
            props.get("artifactId"),
            props.get("version"),
        ) else {
            continue;
        };
        let current = ArtifactKey {
            group: g.clone(),
            artifact: a.clone(),
            version: v.clone(),
        };
        if artifact.is_none() || jar_name.contains(&format!("{a}-{v}")) {
            artifact = Some(current);
        }
    }
    artifact
}

/// `Properties.load` for plain `key=value` / `key: value` lines.
fn parse_properties(text: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let split = line.find(['=', ':']).unwrap_or(line.len());
        let key = line[..split].trim_end().to_owned();
        let value = line.get(split + 1..).unwrap_or("").trim_start().to_owned();
        out.insert(key, value);
    }
    out
}

/// SHA-1 (`HashProvider.SHA1`) as lower-case hex.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

struct ZipEntry {
    name: String,
    method: u16,
    compressed: usize,
    local_header: usize,
}

struct Zip {
    data: Vec<u8>,
    entries: Vec<ZipEntry>,
}

impl Zip {
    fn open(path: &Path) -> Option<Zip> {
        let data = std::fs::read(path).ok()?;
        let u16le = |i: usize| -> Option<usize> {
            Some(u16::from_le_bytes([*data.get(i)?, *data.get(i + 1)?]) as usize)
        };
        let u32le = |i: usize| -> Option<usize> {
            Some(u32::from_le_bytes([
                *data.get(i)?,
                *data.get(i + 1)?,
                *data.get(i + 2)?,
                *data.get(i + 3)?,
            ]) as usize)
        };
        let min = data.len().saturating_sub(22 + 65535);
        let mut i = data.len().checked_sub(22)?;
        let eocd = loop {
            if data[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
                break i;
            }
            if i == min || i == 0 {
                return None;
            }
            i -= 1;
        };
        let count = u16le(eocd + 10)?;
        let mut off = u32le(eocd + 16)?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            if data.get(off..off + 4)? != [0x50, 0x4b, 0x01, 0x02] {
                break;
            }
            let (name_len, extra_len, comment_len) =
                (u16le(off + 28)?, u16le(off + 30)?, u16le(off + 32)?);
            let name =
                String::from_utf8_lossy(data.get(off + 46..off + 46 + name_len)?).into_owned();
            entries.push(ZipEntry {
                name,
                method: u16le(off + 10)? as u16,
                compressed: u32le(off + 20)?,
                local_header: u32le(off + 42)?,
            });
            off += 46 + name_len + extra_len + comment_len;
        }
        Some(Zip { data, entries })
    }

    fn read(&self, entry: &ZipEntry) -> Option<Vec<u8>> {
        let h = entry.local_header;
        let name_len =
            u16::from_le_bytes([*self.data.get(h + 26)?, *self.data.get(h + 27)?]) as usize;
        let extra_len =
            u16::from_le_bytes([*self.data.get(h + 28)?, *self.data.get(h + 29)?]) as usize;
        let start = h + 30 + name_len + extra_len;
        let raw = self.data.get(start..start + entry.compressed)?;
        match entry.method {
            0 => Some(raw.to_vec()),
            8 => inflate(raw),
            _ => None,
        }
    }
}

/// RFC 1951 inflate.
fn inflate(input: &[u8]) -> Option<Vec<u8>> {
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
        bit: u32,
        count: u32,
    }
    impl Bits<'_> {
        fn need(&mut self, n: u32) -> Option<()> {
            while self.count < n {
                self.bit |= (*self.data.get(self.pos)? as u32) << self.count;
                self.pos += 1;
                self.count += 8;
            }
            Some(())
        }
        fn bits(&mut self, n: u32) -> Option<u32> {
            if n == 0 {
                return Some(0);
            }
            self.need(n)?;
            let v = self.bit & ((1u32 << n) - 1);
            self.bit >>= n;
            self.count -= n;
            Some(v)
        }
    }
    struct Huffman {
        counts: [u16; 16],
        symbols: Vec<u16>,
    }
    impl Huffman {
        fn new(lengths: &[u8]) -> Huffman {
            let mut counts = [0u16; 16];
            for &l in lengths {
                counts[l as usize] += 1;
            }
            counts[0] = 0;
            let mut offsets = [0u16; 16];
            for i in 1..16 {
                offsets[i] = offsets[i - 1] + counts[i - 1];
            }
            let mut symbols = vec![0u16; lengths.len()];
            for (symbol, &l) in lengths.iter().enumerate() {
                if l != 0 {
                    symbols[offsets[l as usize] as usize] = symbol as u16;
                    offsets[l as usize] += 1;
                }
            }
            Huffman { counts, symbols }
        }
        fn decode(&self, b: &mut Bits) -> Option<u16> {
            let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
            for len in 1..16 {
                code |= b.bits(1)? as i32;
                let count = self.counts[len] as i32;
                if code - count < first {
                    return self.symbols.get((index + (code - first)) as usize).copied();
                }
                index += count;
                first += count;
                first <<= 1;
                code <<= 1;
            }
            None
        }
    }
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut b = Bits {
        data: input,
        pos: 0,
        bit: 0,
        count: 0,
    };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = b.bits(1)?;
        match b.bits(2)? {
            0 => {
                b.bit = 0;
                b.count = 0;
                let len =
                    u16::from_le_bytes([*b.data.get(b.pos)?, *b.data.get(b.pos + 1)?]) as usize;
                b.pos += 4;
                out.extend_from_slice(b.data.get(b.pos..b.pos + len)?);
                b.pos += len;
            }
            kind @ (1 | 2) => {
                let (lit, dist) = if kind == 1 {
                    let mut l = [0u8; 288];
                    for (i, v) in l.iter_mut().enumerate() {
                        *v = match i {
                            0..=143 => 8,
                            144..=255 => 9,
                            256..=279 => 7,
                            _ => 8,
                        };
                    }
                    (Huffman::new(&l), Huffman::new(&[5u8; 30]))
                } else {
                    let nlen = b.bits(5)? as usize + 257;
                    let ndist = b.bits(5)? as usize + 1;
                    let ncode = b.bits(4)? as usize + 4;
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut lengths = [0u8; 19];
                    for &o in ORDER.iter().take(ncode) {
                        lengths[o] = b.bits(3)? as u8;
                    }
                    let code_huffman = Huffman::new(&lengths);
                    let mut all = vec![0u8; nlen + ndist];
                    let mut i = 0;
                    while i < nlen + ndist {
                        let sym = code_huffman.decode(&mut b)?;
                        if sym < 16 {
                            all[i] = sym as u8;
                            i += 1;
                        } else {
                            let (value, repeat) = match sym {
                                16 => (*all.get(i.checked_sub(1)?)?, 3 + b.bits(2)? as usize),
                                17 => (0, 3 + b.bits(3)? as usize),
                                _ => (0, 11 + b.bits(7)? as usize),
                            };
                            if i + repeat > nlen + ndist {
                                return None;
                            }
                            all[i..i + repeat].fill(value);
                            i += repeat;
                        }
                    }
                    (Huffman::new(&all[..nlen]), Huffman::new(&all[nlen..]))
                };
                loop {
                    let sym = lit.decode(&mut b)? as usize;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let s = sym - 257;
                        let length = *LEN_BASE.get(s)? as usize
                            + b.bits(*LEN_EXTRA.get(s)? as u32)? as usize;
                        let ds = dist.decode(&mut b)? as usize;
                        let distance = *DIST_BASE.get(ds)? as usize
                            + b.bits(*DIST_EXTRA.get(ds)? as u32)? as usize;
                        if distance > out.len() {
                            return None;
                        }
                        for _ in 0..length {
                            out.push(out[out.len() - distance]);
                        }
                    }
                }
            }
            _ => return None,
        }
        if last == 1 {
            return Some(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn extracts_the_first_search_hit() {
        let json = serde_json::json!({"response": {"numFound": 1, "docs": [{"g": "com.kotcrab.remark", "a": "remark", "v": "1.2.0"}]}});
        assert_eq!(
            Some(ArtifactKey {
                group: "com.kotcrab.remark".into(),
                artifact: "remark".into(),
                version: "1.2.0".into()
            }),
            extract_key(&json)
        );
        assert_eq!(
            None,
            extract_key(&serde_json::json!({"response": {"numFound": 0, "docs": []}}))
        );
    }
}

/// The bytes of the entry `name` of the zip archive `path`.
pub(crate) fn read_zip_entry(path: &Path, name: &str) -> Option<Vec<u8>> {
    let zip = Zip::open(path)?;
    let entry = zip.entries.iter().find(|e| e.name == name)?;
    zip.read(entry)
}

#[cfg(test)]
mod checksum_tests {
    use super::*;

    #[test]
    fn verifies_renamed_cached_artifacts_and_rejects_forged_checksums() {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().join("repository");
        let artifact = repository.join("example/library/1.0/library-1.0.jar");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        let renamed = temporary.path().join("renamed.jar");
        std::fs::write(&renamed, b"original artifact").unwrap();
        std::fs::write(&artifact, b"different content").unwrap();
        let checksum = artifact.with_extension("jar.sha1");
        std::fs::write(&checksum, sha1_hex(b"original artifact")).unwrap();
        assert_eq!(None, identify_by_local_checksum(&renamed, &repository));
        std::fs::write(&artifact, b"original artifact").unwrap();
        assert_eq!(
            Some(ArtifactKey {
                group: "example".into(),
                artifact: "library".into(),
                version: "1.0".into()
            }),
            identify_by_local_checksum(&renamed, &repository)
        );
        std::fs::write(&checksum, sha1_hex(b"different content")).unwrap();
        assert_eq!(None, identify_by_local_checksum(&renamed, &repository));
    }
}
