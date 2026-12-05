//! Reference-vector CSV parsing for `selfcheck` and `bench`.
//!
//! Two schemas are accepted:
//! - standalone: `pubkey, nonce, miningseed, [shift,] score`
//! - ant chain: `chain, depth, pubkey, nonce, anchor, seed, [shift,] score[, childAnnHash]`

use crate::scoring::parse_hex32;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct StandaloneRow {
    pub pubkey: [u8; 32],
    pub nonce: [u8; 32],
    pub seed: [u8; 32],
    pub score: u32,
    pub shift: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct AntNode {
    pub depth: u32,
    pub pubkey: [u8; 32],
    pub nonce: [u8; 32],
    pub anchor: [u8; 32],
    pub seed: [u8; 32],
    pub score: u32,
    pub shift: Option<u32>,
    /// Node `childAnnHash`: the first four K12(ANN) bytes read as a
    /// little-endian u32, stored in the CSV as that value's hex.
    pub child_hash: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct AntChain {
    pub id: u32,
    pub nodes: Vec<AntNode>,
}

#[derive(Clone, Debug)]
pub enum Dataset {
    Standalone(Vec<StandaloneRow>),
    Ant(Vec<AntChain>),
}

impl Dataset {
    pub fn label(&self) -> &'static str {
        match self {
            Dataset::Standalone(_) => "standalone",
            Dataset::Ant(_) => "ant",
        }
    }
}

fn split(line: &str) -> Vec<String> {
    line.split(',')
        .map(|field| field.trim().to_string())
        .collect()
}

fn column(header: &[String], name: &str) -> Option<usize> {
    header
        .iter()
        .position(|field| field.eq_ignore_ascii_case(name))
}

fn required<'a>(fields: &'a [String], header: &[String], name: &str) -> Result<&'a str> {
    let index = column(header, name).ok_or_else(|| anyhow::anyhow!("missing '{name}' column"))?;
    fields
        .get(index)
        .map(String::as_str)
        .ok_or_else(|| anyhow::anyhow!("row is shorter than the header"))
}

fn optional<'a>(fields: &'a [String], header: &[String], name: &str) -> Option<&'a str> {
    column(header, name)
        .and_then(|index| fields.get(index))
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

fn parse_score(value: &str) -> Result<u32> {
    value
        .parse::<u32>()
        .with_context(|| format!("invalid score '{value}'"))
}

fn parse_shift(fields: &[String], header: &[String]) -> Result<Option<u32>> {
    optional(fields, header, "shift")
        .map(parse_score)
        .transpose()
}

fn parse_child_hash(fields: &[String], header: &[String]) -> Result<Option<u32>> {
    let Some(raw) = optional(fields, header, "childAnnHash") else {
        return Ok(None);
    };
    let value = u32::from_str_radix(raw.trim_start_matches("0x"), 16)
        .with_context(|| format!("invalid childAnnHash '{raw}'"))?;
    Ok(Some(value))
}

/// Locate the reference task and golden CSVs (env override, then the research tree).
pub fn testdata_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("GLYPH_POOL_TESTDATA") {
        let path = PathBuf::from(dir);
        if path.join("bpp9000.task").exists() {
            return Some(path);
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for relative in [
        "../research/src/core/test/data",
        "../research/src/Qiner/test/data",
        "../../research/src/core/test/data",
        "../../research/src/Qiner/test/data",
    ] {
        let path = manifest.join(relative);
        if path.join("bpp9000.task").exists() {
            return Some(path);
        }
    }
    None
}

pub fn load(path: &Path) -> Result<Dataset> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read vectors at {}", path.display()))?;
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header_line = lines.next().context("vector file is empty")?;
    let header = split(header_line);
    let header_lower = header.join(",").to_ascii_lowercase();
    if header_lower.contains("chain") {
        load_ant(&header, lines)
    } else {
        load_standalone(&header, lines)
    }
}

fn load_standalone<'a>(header: &[String], lines: impl Iterator<Item = &'a str>) -> Result<Dataset> {
    let mut rows = Vec::new();
    for line in lines {
        let fields = split(line);
        rows.push(StandaloneRow {
            pubkey: parse_hex32(required(&fields, header, "pubkey")?)?,
            nonce: parse_hex32(required(&fields, header, "nonce")?)?,
            seed: parse_hex32(required(&fields, header, "miningseed")?)?,
            score: parse_score(required(&fields, header, "score")?)?,
            shift: parse_shift(&fields, header)?,
        });
    }
    Ok(Dataset::Standalone(rows))
}

fn load_ant<'a>(header: &[String], lines: impl Iterator<Item = &'a str>) -> Result<Dataset> {
    let mut order: Vec<u32> = Vec::new();
    let mut chains: HashMap<u32, AntChain> = HashMap::new();
    for line in lines {
        let fields = split(line);
        let id: u32 = required(&fields, header, "chain")?
            .parse()
            .context("invalid chain id")?;
        let depth: u32 = required(&fields, header, "depth")?
            .parse()
            .context("invalid depth")?;
        let node = AntNode {
            depth,
            pubkey: parse_hex32(required(&fields, header, "pubkey")?)?,
            nonce: parse_hex32(required(&fields, header, "nonce")?)?,
            anchor: parse_hex32(required(&fields, header, "anchor")?)?,
            seed: parse_hex32(required(&fields, header, "seed")?)?,
            score: parse_score(required(&fields, header, "score")?)?,
            shift: parse_shift(&fields, header)?,
            child_hash: parse_child_hash(&fields, header)?,
        };
        let chain = chains.entry(id).or_insert_with(|| {
            order.push(id);
            AntChain {
                id,
                nodes: Vec::new(),
            }
        });
        chain.nodes.push(node);
    }
    let mut out = Vec::with_capacity(order.len());
    for id in order {
        let mut chain = chains.remove(&id).expect("chain id was just inserted");
        chain.nodes.sort_by_key(|node| node.depth);
        out.push(chain);
    }
    Ok(Dataset::Ant(out))
}

/// Children whose parent network and shift come from the previous depth.
#[derive(Clone, Debug)]
pub struct ChainStep<'a> {
    pub node: &'a AntNode,
    pub parent_shift: u32,
    pub limit: u32,
}

#[cfg(test)]
mod tests {
    use super::Dataset;
    use std::io::Write;

    fn write_temp(contents: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        file
    }

    #[test]
    fn parses_standalone_with_and_without_shift() {
        let zero = "00".repeat(32);
        let one = "01".repeat(32);
        let body = format!(
            "pubkey, nonce, miningseed, shift, score\n{zero}, {one}, {zero}, 4, 1234\n{one}, {zero}, {one}, 0, 99\n"
        );
        let file = write_temp(&body);
        let Dataset::Standalone(rows) = super::load(file.path()).unwrap() else {
            panic!("expected standalone dataset");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].shift, Some(4));
        assert_eq!(rows[0].score, 1234);
        assert_eq!(rows[1].shift, Some(0));

        let body = format!("pubkey, nonce, miningseed, score\n{zero}, {one}, {zero}, 7\n");
        let file = write_temp(&body);
        let Dataset::Standalone(rows) = super::load(file.path()).unwrap() else {
            panic!("expected standalone dataset");
        };
        assert_eq!(rows[0].shift, None);
        assert_eq!(rows[0].score, 7);
    }

    #[test]
    fn groups_and_sorts_ant_chains() {
        let zero = "00".repeat(32);
        let one = "01".repeat(32);
        let body = format!(
            "chain, depth, pubkey, nonce, anchor, seed, shift, score, childAnnHash\n\
             7, 1, {zero}, {one}, {zero}, {one}, 3, 22, deadbeef\n\
             7, 0, {zero}, {one}, {zero}, {one}, 0, 11, {zero}\n"
        );
        let file = write_temp(&body);
        let Dataset::Ant(chains) = super::load(file.path()).unwrap() else {
            panic!("expected ant dataset");
        };
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].nodes.len(), 2);
        assert_eq!(chains[0].nodes[0].depth, 0);
        assert_eq!(chains[0].nodes[0].score, 11);
        assert_eq!(chains[0].nodes[1].child_hash, Some(0xdead_beef));
    }

    #[test]
    fn rejects_missing_required_column() {
        let file = write_temp("pubkey, nonce, score\n00, 00, 1\n");
        assert!(super::load(file.path()).is_err());
    }
}
