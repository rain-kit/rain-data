//! 把 SQL Server 的 hierarchyid、geography、geometry 从 CLR 序列化字节转成文本。
//! 格式见 [MS-SSCLRT]。解不开时返回 None，调用方仍按二进制显示。

/// hierarchyid 的路径，例如 `/1/2/`。根节点是 `/`。
pub fn hierarchyid(data: &[u8]) -> Option<String> {
    if data.len() > 892 {
        return None;
    }
    if data.is_empty() {
        return Some("/".into());
    }
    let mut bits = Bits::new(data);
    let mut out = String::from("/");
    let mut labels = 0usize;
    let mut dotted = false;
    while !bits.rest_zero() {
        let (mut n, last) = read_label(&mut bits)?;
        if !last {
            n -= 1;
        }
        if labels > 0 {
            out.push(if dotted { '.' } else { '/' });
        }
        out.push_str(&n.to_string());
        labels += 1;
        dotted = !last;
    }
    if labels == 0 {
        return Some("/".into());
    }
    if dotted {
        return None;
    }
    out.push('/');
    Some(out)
}

/// geography / geometry 的 WKT。geography 按 SQL Server 的约定写成经度在前。
/// SRID 不是默认值（geography 4326、geometry 0）时写成 `SRID=n;WKT`，写回时才不会丢。
pub fn spatial(data: &[u8], geography: bool) -> Option<String> {
    let s = Spatial::parse(data, geography)?;
    let wkt = s.wkt()?;
    let default = if geography { 4326 } else { 0 };
    Some(if s.srid == default {
        wkt
    } else {
        format!("SRID={};{wkt}", s.srid)
    })
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn rest_zero(&self) -> bool {
        (self.at..self.data.len() * 8).all(|i| self.data[i / 8] & (0x80 >> (i % 8)) == 0)
    }

    fn read(&mut self, n: usize) -> Option<u64> {
        if n > 64 || self.data.len() * 8 - self.at < n {
            return None;
        }
        let mut v = 0u64;
        for _ in 0..n {
            let bit = (self.data[self.at / 8] >> (7 - self.at % 8)) & 1;
            v = (v << 1) | u64::from(bit);
            self.at += 1;
        }
        Some(v)
    }
}

/// (L 前缀, O 的位模式：x 是数据位, 范围下限)
const LEVELS: &[(&str, &str, i64)] = &[
    (
        "000100",
        "xxxxxxxxxxxxxx0xxxxxxxxxxxxxxxxxxxxx0xxxxxx0xxx0x1xxx",
        -281479271682120,
    ),
    (
        "000101",
        "xxxxxxxxxxxxxxxxxxx0xxxxxx0xxx0x1xxx",
        -4294971464,
    ),
    ("000110", "xxxxx0xxx0x1xxx", -4168),
    ("0010", "xx0x1xxx", -72),
    ("00111", "xxx", -8),
    ("01", "xx", 0),
    ("100", "xx", 4),
    ("101", "xxx", 8),
    ("110", "xx0x1xxx", 16),
    ("1110", "xxx0xxx0x1xxx", 80),
    ("11110", "xxxxx0xxx0x1xxx", 1104),
    ("111110", "xxxxxxxxxxxxxxxxxxx0xxxxxx0xxx0x1xxx", 5200),
    (
        "111111",
        "xxxxxxxxxxxxxx0xxxxxxxxxxxxxxxxxxxxx0xxxxxx0xxx0x1xxx",
        4294972496,
    ),
];

fn read_label(bits: &mut Bits) -> Option<(i64, bool)> {
    let start = bits.at;
    for (prefix, pattern, min) in LEVELS {
        bits.at = start;
        if !read_prefix(bits, prefix) {
            continue;
        }
        let mut payload = 0u64;
        let mut ok = true;
        for c in pattern.chars() {
            let Some(b) = bits.read(1) else {
                ok = false;
                break;
            };
            match c {
                'x' => payload = (payload << 1) | b,
                '0' if b == 0 => {}
                '1' if b == 1 => {}
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let last = bits.read(1)? == 1;
            return Some((min + payload as i64, last));
        }
    }
    None
}

fn read_prefix(bits: &mut Bits, prefix: &str) -> bool {
    for c in prefix.chars() {
        match bits.read(1) {
            Some(b) if (c == '1') == (b == 1) => {}
            _ => return false,
        }
    }
    true
}

struct Spatial {
    srid: i32,
    version: u8,
    props: u8,
    points: Vec<(f64, f64)>,
    z: Vec<f64>,
    m: Vec<f64>,
    figures: Vec<(u8, i32)>,
    shapes: Vec<(i32, i32, u8)>,
    segments: Vec<u8>,
}

const MAX_DEPTH: u32 = 64;

impl Spatial {
    fn parse(data: &[u8], geography: bool) -> Option<Self> {
        if data.len() < 6 {
            return None;
        }
        let srid = i32::from_le_bytes(data[0..4].try_into().ok()?);
        if srid == -1 {
            return None;
        }
        let version = data[4];
        if version != 1 && version != 2 {
            return None;
        }
        let props = data[5];
        let mut at = 6;
        let single_point = props & 0x08 != 0;
        let single_line = props & 0x10 != 0;
        let npoints = if single_point {
            1
        } else if single_line {
            2
        } else {
            read_u32(data, &mut at)? as usize
        };
        let mut points = Vec::with_capacity(npoints.min(data.len()));
        for _ in 0..npoints {
            let a = read_f64(data, &mut at)?;
            let b = read_f64(data, &mut at)?;
            points.push(if geography { (b, a) } else { (a, b) });
        }
        let z = if props & 0x01 != 0 {
            read_f64s(data, &mut at, npoints)?
        } else {
            Vec::new()
        };
        let m = if props & 0x02 != 0 {
            read_f64s(data, &mut at, npoints)?
        } else {
            Vec::new()
        };
        let (figures, shapes, segments) = if single_point {
            (
                vec![(if version >= 2 { 0 } else { 1 }, 0)],
                vec![(-1, 0, 1)],
                Vec::new(),
            )
        } else if single_line {
            (vec![(1, 0)], vec![(-1, 0, 2)], Vec::new())
        } else {
            let nf = read_u32(data, &mut at)? as usize;
            let mut figures = Vec::with_capacity(nf.min(data.len()));
            for _ in 0..nf {
                let attr = *data.get(at)?;
                at += 1;
                figures.push((attr, read_i32(data, &mut at)?));
            }
            let ns = read_u32(data, &mut at)? as usize;
            if ns == 0 {
                return None;
            }
            let mut shapes = Vec::with_capacity(ns.min(data.len()));
            for _ in 0..ns {
                shapes.push((
                    read_i32(data, &mut at)?,
                    read_i32(data, &mut at)?,
                    *data.get(at)?,
                ));
                at += 1;
            }
            let segments = if version >= 2 && at + 4 <= data.len() {
                let n = read_u32(data, &mut at)? as usize;
                data.get(at..at + n)?.to_vec()
            } else {
                Vec::new()
            };
            (figures, shapes, segments)
        };
        Some(Self {
            srid,
            version,
            props,
            points,
            z,
            m,
            figures,
            shapes,
            segments,
        })
    }

    fn wkt(&self) -> Option<String> {
        let mut seg = 0usize;
        self.shape_wkt(0, &mut seg, 0)
    }

    fn shape_wkt(&self, i: usize, seg: &mut usize, depth: u32) -> Option<String> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (_, _, ty) = *self.shapes.get(i)?;
        let name = match ty {
            0x01 => "POINT",
            0x02 => "LINESTRING",
            0x03 => "POLYGON",
            0x04 => "MULTIPOINT",
            0x05 => "MULTILINESTRING",
            0x06 => "MULTIPOLYGON",
            0x07 => "GEOMETRYCOLLECTION",
            0x08 => "CIRCULARSTRING",
            0x09 => "COMPOUNDCURVE",
            0x0A => "CURVEPOLYGON",
            0x0B => return Some("FULLGLOBE".into()),
            _ => return None,
        };
        Some(format!("{name} {}", self.shape_body(i, ty, seg, depth)?))
    }

    fn shape_body(&self, i: usize, ty: u8, seg: &mut usize, depth: u32) -> Option<String> {
        match ty {
            0x01 | 0x02 | 0x08 => match self.figures_of(i)? {
                (f, t) if t > f => {
                    let (a, b) = self.points_of(f)?;
                    Some(self.ring_text(a, b))
                }
                _ => Some("EMPTY".into()),
            },
            0x03 | 0x09 | 0x0A => {
                let (f, t) = self.figures_of(i)?;
                if t <= f {
                    return Some("EMPTY".into());
                }
                if ty == 0x09 {
                    return self.compound(f, seg);
                }
                let mut rings = Vec::new();
                for fig in f..t {
                    rings.push(self.ring(fig, ty == 0x0A, seg)?);
                }
                Some(format!("({})", rings.join(", ")))
            }
            0x04..=0x07 => {
                let mut parts = Vec::new();
                let mut j = i + 1;
                while let Some(&(parent, _, k)) = self.shapes.get(j) {
                    let Ok(parent) = usize::try_from(parent) else {
                        break;
                    };
                    if parent < i || parent >= j {
                        break;
                    }
                    if parent == i {
                        if ty == 0x07 {
                            parts.push(self.shape_wkt(j, seg, depth + 1)?);
                        } else {
                            parts.push(self.shape_body(j, k, seg, depth + 1)?);
                        }
                    }
                    j += 1;
                }
                if parts.is_empty() {
                    Some("EMPTY".into())
                } else {
                    Some(format!("({})", parts.join(", ")))
                }
            }
            _ => None,
        }
    }

    fn figures_of(&self, i: usize) -> Option<(usize, usize)> {
        let fig = self.shapes.get(i)?.1;
        let Ok(from) = usize::try_from(fig) else {
            return Some((0, 0));
        };
        let to = (i + 1..self.shapes.len())
            .find_map(|j| usize::try_from(self.shapes[j].1).ok())
            .unwrap_or(self.figures.len());
        (from <= to && to <= self.figures.len()).then_some((from, to))
    }

    fn points_of(&self, f: usize) -> Option<(usize, usize)> {
        let from = usize::try_from(self.figures.get(f)?.1).ok()?;
        let to = if f + 1 < self.figures.len() {
            usize::try_from(self.figures[f + 1].1).ok()?
        } else {
            self.points.len()
        };
        (from <= to && to <= self.points.len()).then_some((from, to))
    }

    fn ring(&self, fig: usize, curved: bool, seg: &mut usize) -> Option<String> {
        let attr = self.figures.get(fig)?.0;
        let (a, b) = self.points_of(fig)?;
        match (curved && self.version == 2, attr) {
            (true, 2) => Some(format!("CIRCULARSTRING {}", self.ring_text(a, b))),
            (true, 3) => Some(format!("COMPOUNDCURVE {}", self.compound(fig, seg)?)),
            _ => Some(self.ring_text(a, b)),
        }
    }

    fn compound(&self, fig: usize, seg: &mut usize) -> Option<String> {
        let (a, b) = self.points_of(fig)?;
        if b <= a + 1 {
            return None;
        }
        let mut out = String::from("(");
        let mut k = a;
        let mut open = false;
        while k + 1 < b {
            let s = *self.segments.get(*seg)?;
            *seg += 1;
            match s {
                0 | 1 if open => {
                    let n = if s == 0 { 1 } else { 2 };
                    for p in k + 1..=k + n {
                        if p >= b {
                            return None;
                        }
                        out.push_str(", ");
                        out.push_str(&self.coord_at(p));
                    }
                    k += n;
                }
                2 | 3 => {
                    if open {
                        out.push_str("), ");
                    }
                    let n = if s == 2 { 1 } else { 2 };
                    if k + n >= b {
                        return None;
                    }
                    if s == 3 {
                        out.push_str("CIRCULARSTRING ");
                    }
                    out.push('(');
                    for p in k..=k + n {
                        if p > k {
                            out.push_str(", ");
                        }
                        out.push_str(&self.coord_at(p));
                    }
                    open = true;
                    k += n;
                }
                _ => return None,
            }
        }
        if open {
            out.push(')');
        }
        out.push(')');
        Some(out)
    }

    fn ring_text(&self, from: usize, to: usize) -> String {
        if from >= to {
            return "EMPTY".into();
        }
        let body: Vec<String> = (from..to).map(|i| self.coord_at(i)).collect();
        format!("({})", body.join(", "))
    }

    fn coord_at(&self, i: usize) -> String {
        let (x, y) = self.points[i];
        let mut s = format!("{} {}", fmt_f64(x), fmt_f64(y));
        let z = self.z.get(i).copied().filter(|v| !v.is_nan());
        let m = self.m.get(i).copied().filter(|v| !v.is_nan());
        match (self.props & 0x01 != 0, self.props & 0x02 != 0, z, m) {
            (true, _, Some(z), Some(m)) => {
                s.push_str(&format!(" {} {}", fmt_f64(z), fmt_f64(m)));
            }
            (true, true, Some(z), None) => s.push_str(&format!(" {} NULL", fmt_f64(z))),
            (true, false, Some(z), _) => s.push_str(&format!(" {}", fmt_f64(z))),
            (true, true, None, Some(m)) => s.push_str(&format!(" NULL {}", fmt_f64(m))),
            (false, true, _, Some(m)) => s.push_str(&format!(" NULL {}", fmt_f64(m))),
            (true, _, None, _) => s.push_str(" NULL"),
            (false, true, _, None) => s.push_str(" NULL"),
            _ => {}
        }
        s
    }
}

fn fmt_f64(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn read_u32(data: &[u8], at: &mut usize) -> Option<u32> {
    let v = u32::from_le_bytes(data.get(*at..*at + 4)?.try_into().ok()?);
    *at += 4;
    Some(v)
}

fn read_i32(data: &[u8], at: &mut usize) -> Option<i32> {
    let v = i32::from_le_bytes(data.get(*at..*at + 4)?.try_into().ok()?);
    *at += 4;
    Some(v)
}

fn read_f64(data: &[u8], at: &mut usize) -> Option<f64> {
    let v = f64::from_le_bytes(data.get(*at..*at + 8)?.try_into().ok()?);
    *at += 8;
    Some(v)
}

fn read_f64s(data: &[u8], at: &mut usize, n: usize) -> Option<Vec<f64>> {
    (0..n).map(|_| read_f64(data, at)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn hierarchy_paths() {
        assert_eq!(hierarchyid(&[]).as_deref(), Some("/"));
        assert_eq!(hierarchyid(&hex("58")).as_deref(), Some("/1/"));
        assert_eq!(hierarchyid(&hex("5B40")).as_deref(), Some("/1/2/"));
        assert_eq!(hierarchyid(&hex("62C0")).as_deref(), Some("/1.1/"));
        assert_eq!(hierarchyid(&hex("52C0")).as_deref(), Some("/0.1/"));
        assert_eq!(hierarchyid(&hex("3F80")).as_deref(), Some("/-1/"));
        assert_eq!(hierarchyid(&hex("E02640")).as_deref(), Some("/100/"));
        assert_eq!(hierarchyid(&hex("80FD38")).as_deref(), Some("/3.-2.7/"));
        assert_eq!(hierarchyid(&hex("6240")).as_deref(), Some("/1.0/"));
        assert_eq!(
            hierarchyid(&hex("FC0000540B9D9910")).as_deref(),
            Some("/5000000000/")
        );
    }

    #[test]
    fn geography_point() {
        let bytes = hex("E6100000010C00000000000024400000000000003440");
        assert_eq!(spatial(&bytes, true).as_deref(), Some("POINT (20 10)"));
    }

    #[test]
    fn geometry_point() {
        let mut bytes = vec![0, 0, 0, 0, 1, 0x0C];
        bytes.extend_from_slice(&20f64.to_le_bytes());
        bytes.extend_from_slice(&10f64.to_le_bytes());
        assert_eq!(spatial(&bytes, false).as_deref(), Some("POINT (20 10)"));
        bytes[..4].copy_from_slice(&3857i32.to_le_bytes());
        assert_eq!(
            spatial(&bytes, false).as_deref(),
            Some("SRID=3857;POINT (20 10)")
        );
        // 点数是假的：不能按它分配内存。
        assert_eq!(
            spatial(&[0, 0, 0, 0, 1, 4, 255, 255, 255, 255], false),
            None
        );
    }
}
