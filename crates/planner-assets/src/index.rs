//! Bounded prefix128 FlatBuffers reader. References are bundle vector positions.
use crate::{Result, invalid, safe};
use std::collections::{BTreeMap, BTreeSet};
pub type Graph = BTreeMap<String, Vec<String>>;
struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn bytes(&self, p: usize, n: usize) -> Result<&[u8]> {
        if p < 128 {
            return Err(invalid("index below prefix"));
        }
        self.0
            .get(p..p.checked_add(n).ok_or_else(|| invalid("index overflow"))?)
            .ok_or_else(|| invalid("index bounds"))
    }
    fn u32(&self, p: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(p, 4)?.try_into().unwrap()))
    }
    fn u16(&self, p: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(p, 2)?.try_into().unwrap()))
    }
    fn pointer(&self, p: usize) -> Result<usize> {
        let v = self.u32(p)? as usize;
        if v < 4 {
            return Err(invalid("index pointer"));
        }
        let target = p
            .checked_add(v)
            .ok_or_else(|| invalid("index pointer overflow"))?;
        self.bytes(target, 4)?;
        Ok(target)
    }
    fn fields(&self, p: usize, max: usize) -> Result<Vec<Option<usize>>> {
        let distance = self.u32(p)? as i32 as i64;
        let v = (p as i64)
            .checked_sub(distance)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| invalid("index vtable"))?;
        let len = self.u16(v)? as usize;
        let size = self.u16(v + 2)? as usize;
        if len < 4 || !len.is_multiple_of(2) || (len - 4) / 2 > max || size < 4 {
            return Err(invalid("index layout changed"));
        }
        self.bytes(p, size)?;
        self.bytes(v, len)?;
        let mut out = vec![None; max];
        for (i, slot) in out.iter_mut().enumerate().take((len - 4) / 2) {
            let offset = self.u16(v + 4 + i * 2)? as usize;
            if offset != 0 {
                if offset < 4 || offset + 4 > size {
                    return Err(invalid("index field"));
                }
                *slot = Some(p + offset);
            }
        }
        Ok(out)
    }
    fn vector(&self, p: Option<usize>, max: usize) -> Result<Vec<usize>> {
        let Some(p) = p else { return Ok(vec![]) };
        let p = self.pointer(p)?;
        let count = self.u32(p)? as usize;
        if count > max {
            return Err(invalid("index vector budget"));
        }
        self.bytes(p + 4, count * 4)?;
        Ok((0..count).map(|i| p + 4 + i * 4).collect())
    }
    fn name(&self, p: Option<usize>) -> Result<String> {
        let p = self.pointer(p.ok_or_else(|| invalid("index missing name"))?)?;
        let size = self.u32(p)? as usize;
        if !(1..=512).contains(&size) || self.bytes(p + 4 + size, 1)? != [0] {
            return Err(invalid("index name length"));
        }
        let name = std::str::from_utf8(self.bytes(p + 4, size)?)
            .map_err(|_| invalid("index name UTF8"))?
            .to_owned();
        safe::relative(&name)?;
        Ok(name)
    }
}
pub fn parse(data: &[u8]) -> Result<Graph> {
    if !(160..=64 * 1024 * 1024).contains(&data.len()) {
        return Err(invalid("index size"));
    }
    let r = Reader(data);
    let f = r.fields(r.pointer(128)?, 3)?;
    if f[0].is_some_and(|p| r.u32(p).map_or(true, |v| v != 0)) {
        return Err(invalid("index reserved field"));
    }
    let records = r.vector(f[1], 100000)?;
    r.vector(f[2], 1000000)?;
    if records.is_empty() {
        return Err(invalid("empty index"));
    }
    let mut names = vec![];
    let mut refs = vec![];
    let mut seen = BTreeSet::new();
    let mut total = 0;
    for p in &records {
        let f = r.fields(r.pointer(*p)?, 4)?;
        let name = r.name(f[0])?;
        if !seen.insert(safe::key(&name)) {
            return Err(invalid("index case aliases"));
        }
        names.push(name);
        let positions = r.vector(f[3], records.len())?;
        total += positions.len();
        if total > 1000000 {
            return Err(invalid("index reference budget"));
        }
        let positions = positions
            .into_iter()
            .map(|p| r.u32(p).map(|v| v as usize))
            .collect::<Result<Vec<_>>>()?;
        if positions.iter().any(|p| *p >= records.len()) {
            return Err(invalid("index dangling reference"));
        }
        refs.push(positions);
    }
    Ok(names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            (
                n.clone(),
                refs[i].iter().map(|j| names[*j].clone()).collect(),
            )
        })
        .collect())
}

/// V080 may add a six-digit hex suffix to the bundle name in both index and
/// manifest. Only explicit roots use this lookup; dependency edges are exact.
pub(crate) fn resolve_root<'a>(graph: &'a Graph, logical: &str) -> Result<Option<&'a str>> {
    if let Some((exact, _)) = graph.get_key_value(logical) {
        return Ok(Some(exact));
    }
    let Some(stem) = logical.strip_suffix(".ab") else {
        return Ok(None);
    };
    let prefix = format!("{stem}.");
    let mut candidates = graph
        .range(prefix.clone()..)
        .map(|(name, _)| name.as_str())
        .take_while(|name| name.starts_with(&prefix))
        .filter(|name| {
            name[prefix.len()..]
                .strip_suffix(".ab")
                .is_some_and(|suffix| {
                    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                })
        });
    let resolved = candidates.next();
    if candidates.next().is_some() {
        return Err(invalid(format!("ambiguous indexed bundle {logical}")));
    }
    Ok(resolved)
}

pub fn closure(graph: &Graph, roots: &[String]) -> Result<Vec<String>> {
    let mut pending = roots.iter().rev().cloned().collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    let mut result = vec![];
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let children = graph
            .get(&name)
            .ok_or_else(|| invalid(format!("missing indexed bundle {name}")))?;
        result.push(name);
        if result.len() > 1000 {
            return Err(invalid("dependency closure budget"));
        }
        pending.extend(children.iter().rev().cloned());
    }
    Ok(result)
}
