//! Java you don't launch through fast-anything: a modded server, a jar, decompiled sources.
//! - `scan --profile` ranks methods from recordings you already have (JFR, spark) against `--sources`
//!   folders, with `--mappings` turning runtime (SRG) method names into the sources' names;
//! - `port --classpath` records calls straight from a jar, `port --calls` imports calls recorded
//!   elsewhere (by the recorder `fast-anything mixin` puts in a Forge mod);
//! - `port --mixin` switches a port on through a generated Mixin in that mod instead of editing
//!   the (decompiled) source; `port --use-crate` lets the port call an existing Rust crate, so its
//!   code is checked against the Java original.

use crate::backend::{Lang, Recording};
use crate::call_paths::{self, Edges};
use crate::hotspot::{self, Hotspot};
use crate::java::{self, Method};
use crate::pipeline::ScanOut;
use crate::state::{Ctx, Port};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const JFR_AGG: &str = include_str!("java/JfrAgg.java");
const ORACLE: &str = include_str!("java/Oracle.java");
/// Seconds one flight-recorder execution sample stands for (JFR's "profile" settings sample every 20 ms).
const JFR_SAMPLE_SECS: f64 = 0.02;
/// Classes below this share of the samples aren't read: a pack has tens of thousands of source files.
const MIN_CLASS_SHARE: f64 = 0.0005;

/// What fast-anything knows about a method of a scan from recordings, by hotspot id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JvmInfo {
    /// The JVM class, as the runtime names it (nested classes with $).
    pub class: String,
    /// The method's name at run time when it differs from the source (an SRG name).
    pub runtime_name: Option<String>,
    /// The Forge mod folder whose Mixin switches the port on.
    pub mixin: Option<String>,
    /// An existing Rust crate the port calls.
    pub use_crate: Option<String>,
}

pub struct ScanOpts {
    pub profiles: Vec<PathBuf>,
    pub sources: Vec<PathBuf>,
    pub mappings: Option<PathBuf>,
    pub methods: Vec<String>,
    pub operation_counts: Option<PathBuf>,
}

/// One frame of a profile, summed: samples (JFR) or milliseconds (spark).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct Frame {
    pub class: String,
    pub method: String,
    pub line: u32,
    pub own: f64,
    pub incl: f64,
}

#[derive(Deserialize)]
struct Agg {
    total: f64,
    frames: Vec<Frame>,
    edges: Vec<(String, String, f64)>,
}

pub fn scan(root: &Path, opts: &ScanOpts) -> Result<ScanOut> {
    ensure!(opts.methods.is_empty() || !opts.sources.is_empty(), "--method requires --sources DIR");
    let operation_counts = match &opts.operation_counts {
        Some(file) => call_paths::read_counts(&root.join(file))?,
        None => Vec::new(),
    };
    let mut ctx = Ctx::open(root)?;
    let java = (!opts.sources.is_empty() || opts.profiles.iter().any(|p| p.extension().is_some_and(|e| e == "jfr")))
        .then(|| java::build_java(&ctx.root))
        .transpose()?;
    let mut notes = Vec::new();
    let (mut frames, mut wall) = (Vec::new(), 0.0);
    let (mut jfr, mut spark) = ((0.0, Edges::new()), (0.0, Edges::new()));
    for p in &opts.profiles {
        let p = if p.is_absolute() { p.clone() } else { ctx.root.join(p) };
        ensure!(p.is_file(), "no profile at {}", p.display());
        ui_step(format!("reading {}", p.display()));
        let (t, f, edges, bucket, seconds) = match p.extension().and_then(|e| e.to_str()) {
            Some("jfr") => {
                let agg = read_jfr(&ctx, java.as_deref().context("no Java runtime for JFR")?, &p)?;
                let edges: Edges = agg.edges.into_iter().map(|(a, b, w)| ((a, b), w)).collect();
                (agg.total, agg.frames, edges, &mut jfr, JFR_SAMPLE_SECS)
            }
            Some("sparkprofile") => {
                let (t, f, edges) = read_spark(&fs::read(&p)?)?;
                (t, f, edges, &mut spark, 0.001)
            }
            _ => bail!("{}: profiles are .jfr (Java Flight Recorder) or .sparkprofile (spark)", p.display()),
        };
        bucket.0 += t;
        for (edge, weight) in edges {
            *bucket.1.entry(edge).or_default() += weight;
        }
        wall += t * seconds;
        frames.extend(f.into_iter().map(|mut f| {
            f.own *= seconds;
            f.incl *= seconds;
            f
        }));
    }
    if opts.profiles.iter().any(|p| p.extension().is_some_and(|e| e == "jfr")) {
        notes.push(format!(
            "JFR time estimates use {} ms per sample summed over every sampled thread",
            JFR_SAMPLE_SECS * 1000.0
        ));
    }
    let names = match &opts.mappings {
        Some(m) => read_mappings(&fs::read_to_string(m).with_context(|| format!("reading {}", m.display()))?),
        None => HashMap::new(),
    };
    // The classes worth reading for port suggestions. Call paths use the recording's edges directly.
    let mut busy: HashMap<String, f64> = HashMap::new();
    for f in &frames {
        *busy.entry(outer(&f.class).to_string()).or_default() += f.incl;
    }
    let mut wanted: HashSet<String> =
        busy.into_iter().filter(|(_, n)| wall > 0.0 && n / wall >= MIN_CLASS_SHARE).map(|(c, _)| c).collect();
    for m in &opts.methods {
        let (class, _) = m.rsplit_once('.').with_context(|| format!("{m}: name a method as  pkg.Class.method"))?;
        wanted.insert(outer(class).to_string());
    }
    let methods = if opts.sources.is_empty() {
        Vec::new()
    } else {
        let files = find_sources(&ctx.root, &opts.sources, &wanted);
        ensure!(!files.is_empty(), "none of the profiled classes is in --sources");
        ui_step(format!("reading {} source files", files.len()));
        java::describe(&ctx, java.as_deref().context("no Java runtime for source analysis")?, &files)?
    };
    let classes: HashSet<_> = methods.iter().map(|m| m.class.as_str()).collect();
    let call_paths = [("JFR execution samples", jfr), ("Spark recorded milliseconds", spark)]
        .into_iter()
        .filter_map(|(unit, (total, edges))| {
            call_paths::summarize(
                unit,
                total,
                edges,
                |id| classes.is_empty() || id.rsplit_once('.').is_some_and(|(class, _)| classes.contains(class)),
                |id| {
                    let (class, method) = id.rsplit_once('.').unwrap_or_default();
                    names.get(method).map_or_else(|| id.clone(), |mapped| format!("{class}.{mapped} ({method})"))
                },
            )
        })
        .collect();
    if opts.sources.is_empty() {
        notes.push("provide --sources DIR to check methods for Rust ports".into());
        return Ok(ScanOut {
            command: Vec::new(),
            wall,
            hotspots: Vec::new(),
            notes,
            app_output: None,
            unprofiled: None,
            call_paths,
            operation_counts,
        });
    }
    let (mut hotspots, info) = rank(&ctx, &methods, &frames, wall, wall.max(1e-9), &names, &opts.methods)?;
    hotspots = hotspot::rank(hotspots, wall.max(1e-9));
    // overloads (Mth.getSeed(int,int,int) and getSeed(Vec3i)) get their line in the id, so port can tell them apart
    let mut seen: HashMap<String, usize> = HashMap::new();
    for h in &hotspots {
        *seen.entry(h.id.clone()).or_default() += 1;
    }
    for h in hotspots.iter_mut().filter(|h| seen[&h.id] > 1) {
        h.id = format!("{}:{}", h.id, h.line);
    }
    ctx.state.jvm = hotspots
        .iter()
        .filter_map(|h| {
            info.get(&(h.module.clone().unwrap_or_default(), h.name.clone(), h.line)).map(|i| (h.id.clone(), i.clone()))
        })
        .collect();
    // a method asked for by name never ran here: its runtime name comes from the mappings' owner and descriptor
    if let Some(m) = &opts.mappings {
        let reverse = reverse_mappings(&fs::read_to_string(m)?);
        for h in &hotspots {
            let Some(i) = ctx.state.jvm.get_mut(&h.id).filter(|i| i.runtime_name.is_none()) else { continue };
            let Ok(desc) = method_descriptor(h) else { continue };
            if let Some(srg) = reverse.get(&(i.class.replace('.', "/"), h.name.clone(), desc)) {
                i.runtime_name = Some(srg.clone());
            }
        }
    }
    ctx.state.command = Vec::new();
    ctx.state.lang = Lang::Java;
    ctx.state.runtime = java;
    ctx.state.base = ".".into();
    ctx.state.wall = wall;
    ctx.state.hotspots = hotspots.clone();
    ctx.state.unprofiled = None;
    ctx.save()?;
    notes.push("this scan came from recordings: record calls with  fast-anything port ID --calls FILE  (see  fast-anything mixin ) or  --classpath JARS".into());
    Ok(ScanOut {
        command: Vec::new(),
        wall,
        hotspots,
        notes,
        app_output: None,
        unprofiled: None,
        call_paths,
        operation_counts,
    })
}

fn ui_step(s: String) {
    crate::ui::step(s);
}

/// The top-level class of a JVM class name: a.b.C$D -> a.b.C.
fn outer(class: &str) -> &str {
    class.split('$').next().unwrap_or(class)
}

type Info = HashMap<(String, String, u32), JvmInfo>;

/// The profile's frames, matched to the methods found in the sources.
fn rank(
    ctx: &Ctx,
    methods: &[Method],
    frames: &[Frame],
    total: f64,
    wall: f64,
    names: &HashMap<String, String>,
    asked: &[String],
) -> Result<(Vec<Hotspot>, Info)> {
    let mut by_name: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (i, m) in methods.iter().enumerate() {
        by_name.entry((m.class.as_str(), m.name.as_str())).or_default().push(i);
    }
    let (mut own, mut incl) = (HashMap::<usize, f64>::new(), HashMap::<usize, f64>::new());
    let mut runtime: HashMap<usize, String> = HashMap::new();
    for f in frames {
        let name = names.get(&f.method).map(String::as_str).unwrap_or(&f.method);
        let Some(cands) = by_name.get(&(f.class.as_str(), name)) else { continue };
        let i =
            *cands.iter().find(|&&i| methods[i].line <= f.line && f.line <= methods[i].end_line).unwrap_or(&cands[0]);
        *own.entry(i).or_default() += f.own;
        *incl.entry(i).or_default() += f.incl;
        if name != f.method {
            runtime.insert(i, f.method.clone());
        }
    }
    let mut keep: Vec<usize> = incl.keys().copied().collect();
    for a in asked {
        let (class, name) = a.rsplit_once('.').unwrap_or_default();
        let hits: Vec<usize> = methods
            .iter()
            .enumerate()
            .filter(|(_, m)| m.name == name && (m.class == class || m.class.replace('$', ".") == class))
            .map(|(i, _)| i)
            .collect();
        ensure!(!hits.is_empty(), "{a} isn't in --sources");
        keep.extend(hits);
    }
    let helpers: Vec<usize> = keep
        .iter()
        .flat_map(|&i| {
            let m = &methods[i];
            methods
                .iter()
                .enumerate()
                .filter(move |(_, h)| h.class == m.class && m.calls.contains(&h.name))
                .map(|(j, _)| j)
        })
        .collect();
    keep.extend(helpers);
    keep.sort_unstable();
    keep.dedup();
    let mut info = Info::new();
    let total = total.max(1e-9);
    let hotspots = keep
        .into_iter()
        .map(|i| {
            let m = &methods[i];
            let h = java::hotspot(ctx, m, total, wall, 0, 0);
            let h = Hotspot {
                tottime: own.get(&i).copied().unwrap_or(0.0) / total * wall,
                cumtime: incl.get(&i).copied().unwrap_or(0.0) / total * wall,
                ..h
            };
            info.insert(
                (h.module.clone().unwrap_or_default(), h.name.clone(), h.line),
                JvmInfo { class: m.class.clone(), runtime_name: runtime.get(&i).cloned(), ..JvmInfo::default() },
            );
            h
        })
        .collect();
    Ok((hotspots, info))
}

/// Runtime method names to source names: a TSV with  srg  and  mojang  columns (Forge's srg-mojang.tsv),
/// else two columns, runtime name first.
pub(crate) fn read_mappings(text: &str) -> HashMap<String, String> {
    let mut lines = text.lines();
    let header: Vec<&str> = lines.clone().next().map(|l| l.split('\t').collect()).unwrap_or_default();
    let col = |n: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(n));
    let (from, to) = match (col("srg"), col("mojang")) {
        (Some(a), Some(b)) => {
            lines.next();
            (a, b)
        }
        _ => (0, 1),
    };
    lines
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            Some((cols.get(from)?.trim().to_string(), cols.get(to)?.trim().to_string()))
        })
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .collect()
}

/// (owner, source name, descriptor) to the runtime name, from a mappings TSV with  srg owner mojang desc  columns.
/// The descriptor is matched as the TSV has it, so a method taking a Minecraft class doesn't match (none can be ported).
pub(crate) fn reverse_mappings(text: &str) -> HashMap<(String, String, String), String> {
    let mut lines = text.lines();
    let header: Vec<String> = lines.next().unwrap_or_default().split('\t').map(|h| h.trim().to_lowercase()).collect();
    let col = |n: &str| header.iter().position(|h| h == n);
    let (Some(s), Some(o), Some(m), Some(d)) = (col("srg"), col("owner"), col("mojang"), col("desc")) else {
        return HashMap::new();
    };
    lines
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            Some(((c.get(o)?.to_string(), c.get(m)?.to_string(), c.get(d)?.to_string()), c.get(s)?.to_string()))
        })
        .collect()
}

/// The source file of each wanted class: the first  a/b/C.java  under the folders, in the order given.
fn find_sources(root: &Path, dirs: &[PathBuf], wanted: &HashSet<String>) -> Vec<PathBuf> {
    // file name -> (path suffix, class): one lookup per file, however many classes are wanted
    let mut by_name: HashMap<String, Vec<(String, &String)>> = HashMap::new();
    for c in wanted {
        let simple = c.rsplit('.').next().unwrap_or(c);
        by_name.entry(format!("{simple}.java")).or_default().push((format!("/{}.java", c.replace('.', "/")), c));
    }
    let mut found: HashMap<&String, PathBuf> = HashMap::new();
    for d in dirs {
        let d = if d.is_absolute() { d.clone() } else { root.join(d) };
        let mut stack = vec![d];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries.into_iter().rev() {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if p.is_dir() {
                    if !name.starts_with('.') && !["build", "target", "out", "node_modules"].contains(&name.as_str()) {
                        stack.push(p);
                    }
                } else if let Some(cands) = by_name.get(&name) {
                    let path = util::forward_slashes(&p);
                    if let Some((_, c)) = cands.iter().find(|(suffix, _)| path.ends_with(suffix.as_str())) {
                        found.entry(*c).or_insert(p);
                    }
                }
            }
        }
        if found.len() == wanted.len() {
            break;
        }
    }
    let mut out: Vec<PathBuf> = found.into_values().collect();
    out.sort();
    out
}

fn read_jfr(ctx: &Ctx, java: &str, file: &Path) -> Result<Agg> {
    let script = ctx.fast.join("JfrAgg.java");
    fs::write(&script, JFR_AGG)?;
    let out = ctx.fast.join("jfr-frames.json");
    let run = output(
        Command::new(java).arg(&script).arg(&out).arg(file).current_dir(&ctx.root).stdin(Stdio::null()),
        "java",
    )?;
    ensure!(run.status.success(), "reading {} failed:\n{}", file.display(), tail(&combined(&run), 20));
    serde_json::from_reader(fs::File::open(out)?).context("reading the summed recording")
}

// ------------------------------------------------------------------ spark

fn varint(b: &[u8], mut i: usize) -> Result<(u64, usize)> {
    let mut x = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(i).context("truncated spark profile")?;
        i += 1;
        x |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok((x, i));
        }
    }
    bail!("bad varint in spark profile")
}

/// A protobuf field: number, wire type, and either the value (varint, fixed) or the range of its bytes.
enum Field {
    Int(u64),
    Bytes(usize, usize),
}

fn fields(b: &[u8], start: usize, end: usize) -> Result<Vec<(u64, Field)>> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        let (key, j) = varint(b, i)?;
        i = j;
        let field = match key & 7 {
            0 => {
                let (v, j) = varint(b, i)?;
                i = j;
                Field::Int(v)
            }
            1 => {
                ensure!(i + 8 <= end, "truncated spark profile");
                i += 8;
                Field::Int(u64::from_le_bytes(b[i - 8..i].try_into()?))
            }
            2 => {
                let (n, j) = varint(b, i)?;
                ensure!(j + n as usize <= end, "truncated spark profile");
                i = j + n as usize;
                Field::Bytes(j, i)
            }
            5 => {
                i += 4;
                Field::Int(u64::from(u32::from_le_bytes(b[i - 4..i].try_into()?)))
            }
            w => bail!("unknown protobuf wire type {w} in spark profile"),
        };
        out.push((key >> 3, field));
    }
    Ok(out)
}

/// A spark .sparkprofile: per thread, a tree of nodes (class 3, method 4, line 6, times 8, children 9; roots 5).
/// Returns the total milliseconds and every node's own and inclusive time, outermost occurrence only.
/// A frame without its times: class, method, line.
type Key = (String, String, u32);

fn read_spark(b: &[u8]) -> Result<(f64, Vec<Frame>, Edges)> {
    struct Node {
        class: String,
        method: String,
        line: u32,
        time: f64,
        kids: Vec<usize>,
    }
    let ints = |b: &[u8], f: &Field| -> Result<Vec<usize>> {
        match *f {
            Field::Int(v) => Ok(vec![v as usize]),
            Field::Bytes(s, e) => {
                let (mut i, mut v) = (s, Vec::new());
                while i < e {
                    let (x, j) = varint(b, i)?;
                    v.push(x as usize);
                    i = j;
                }
                Ok(v)
            }
        }
    };
    let mut sums: HashMap<(String, String, u32), (f64, f64)> = HashMap::new();
    let mut edges = Edges::new();
    let mut total = 0.0;
    for (num, thread) in fields(b, 0, b.len())? {
        let (2, Field::Bytes(s, e)) = (num, thread) else { continue };
        let (mut nodes, mut roots) = (Vec::new(), Vec::new());
        for (n, f) in fields(b, s, e)? {
            match (n, &f) {
                (3, Field::Bytes(s, e)) => {
                    let mut node =
                        Node { class: String::new(), method: String::new(), line: 0, time: 0.0, kids: Vec::new() };
                    for (n, f) in fields(b, *s, *e)? {
                        match (n, &f) {
                            (3, Field::Bytes(s, e)) => node.class = String::from_utf8_lossy(&b[*s..*e]).into_owned(),
                            (4, Field::Bytes(s, e)) => node.method = String::from_utf8_lossy(&b[*s..*e]).into_owned(),
                            (6, Field::Int(v)) => node.line = *v as u32,
                            (8, Field::Bytes(s, e)) => {
                                node.time +=
                                    b[*s..*e].as_chunks::<8>().0.iter().map(|c| f64::from_le_bytes(*c)).sum::<f64>()
                            }
                            (8, Field::Int(v)) => node.time += f64::from_bits(*v),
                            (9, _) => node.kids.extend(ints(b, &f)?),
                            _ => {}
                        }
                    }
                    nodes.push(node);
                }
                (5, _) => roots.extend(ints(b, &f)?),
                _ => {}
            }
        }
        total += roots.iter().filter_map(|&r| nodes.get(r)).map(|n| n.time).sum::<f64>();
        // depth first, counting a frame's inclusive time only at its outermost occurrence on the path
        let mut stack: Vec<(usize, Vec<Key>)> = roots.iter().map(|&r| (r, Vec::new())).collect();
        while let Some((i, path)) = stack.pop() {
            let Some(n) = nodes.get(i) else { continue };
            let key = (n.class.clone(), n.method.clone(), n.line);
            let own = n.time - n.kids.iter().filter_map(|&k| nodes.get(k)).map(|k| k.time).sum::<f64>();
            let e = sums.entry(key.clone()).or_default();
            e.0 += own.max(0.0);
            if !path.iter().any(|(class, method, _)| *class == n.class && *method == n.method) {
                let caller = format!("{}.{}", n.class, n.method);
                for child in n.kids.iter().filter_map(|&k| nodes.get(k)) {
                    let callee = format!("{}.{}", child.class, child.method);
                    *edges.entry((caller.clone(), callee)).or_default() += child.time;
                }
            }
            let outermost = !path.contains(&key);
            if outermost {
                e.1 += n.time;
            }
            let mut path = path;
            if outermost {
                path.push(key);
            }
            for &k in &n.kids {
                stack.push((k, path.clone()));
            }
        }
    }
    let frames =
        sums.into_iter().map(|((class, method, line), (own, incl))| Frame { class, method, line, own, incl }).collect();
    Ok((total, frames, edges))
}

// ------------------------------------------------------------------ recording without the app

/// The JVM method descriptor of a source type, for the types a port can take.
pub(crate) fn descriptor_of(t: &str) -> Option<String> {
    let t = t.replace(' ', "");
    if let Some(elem) = t.strip_suffix("[]") {
        return Some(format!("[{}", descriptor_of(elem)?));
    }
    let raw = t.split('<').next().unwrap_or(&t).trim_start_matches("java.util.").trim_start_matches("java.lang.");
    Some(
        match raw {
            "int" => "I",
            "long" => "J",
            "double" => "D",
            "float" => "F",
            "short" => "S",
            "byte" => "B",
            "boolean" => "Z",
            "char" => "C",
            "void" => "V",
            "String" | "Integer" | "Long" | "Double" | "Float" | "Short" | "Byte" | "Boolean" | "Character" => {
                return Some(format!("Ljava/lang/{raw};"));
            }
            "List" | "ArrayList" | "Collection" | "LinkedList" | "Map" | "HashMap" | "LinkedHashMap" | "TreeMap" => {
                return Some(format!("Ljava/util/{raw};"));
            }
            _ => return None,
        }
        .to_string(),
    )
}

fn method_descriptor(hs: &Hotspot) -> Result<String> {
    let mut d = String::from("(");
    for p in &hs.params {
        let t = p.annotation.as_deref().unwrap_or("Object");
        d.push_str(&descriptor_of(t).with_context(|| format!("{}: can't name the JVM type of {t}", hs.id))?);
    }
    let r = hs.returns.as_deref().unwrap_or("void");
    d.push(')');
    d.push_str(&descriptor_of(r).with_context(|| format!("{}: can't name the JVM type of {r}", hs.id))?);
    Ok(d)
}

fn info(ctx: &Ctx, hs: &Hotspot) -> JvmInfo {
    ctx.state
        .jvm
        .get(&hs.id)
        .cloned()
        .unwrap_or_else(|| JvmInfo { class: hs.module.clone().unwrap_or_default(), ..JvmInfo::default() })
}

/// Recorded calls made elsewhere (a Mixin recorder, another machine): FILE and FILE's .meta.json next to it.
pub fn import_calls(file: &Path, out: &Path) -> Result<Recording> {
    ensure!(file.is_file(), "no recorded calls at {}", file.display());
    let meta = file.with_extension("meta.json");
    ensure!(meta.is_file(), "{} has no {} next to it (the recorder writes both)", file.display(), meta.display());
    fs::copy(file, out).with_context(|| format!("copying {}", file.display()))?;
    fs::copy(&meta, out.with_extension("meta.json"))?;
    serde_json::from_str(&fs::read_to_string(&meta)?).context("reading the recording summary")
}

/// Record calls by calling the method straight from its jar: seeds (a JSON array of arguments per line)
/// from `seeds`, or made up from the parameter types.
pub fn oracle(
    ctx: &Ctx,
    java: &str,
    hs: &Hotspot,
    classpath: &str,
    seeds: Option<&Path>,
    out: &Path,
    limit: usize,
) -> Result<Recording> {
    let i = info(ctx, hs);
    let dir = ctx.fast.join("oracle");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let rec = java::REC.replace("/*PACKAGE*/", "").replace("/*ID*/", &hs.id).replace("/*JSON*/", java::JSON);
    fs::write(dir.join("FastAnythingRec.java"), rec)?;
    fs::write(dir.join("FastAnythingOracle.java"), ORACLE)?;
    let javac = output(
        Command::new(java::tool(java, "javac"))
            .args(["-nowarn", "-d"])
            .arg(&dir)
            .args(["-cp", classpath])
            .arg(dir.join("FastAnythingRec.java"))
            .arg(dir.join("FastAnythingOracle.java")),
        "javac",
    )?;
    ensure!(javac.status.success(), "compiling the recorder failed:\n{}", tail(&combined(&javac), 20));
    let seeds = match seeds {
        Some(s) => s.to_path_buf(),
        None => {
            let types: Vec<String> = hs.params.iter().map(|p| p.annotation.clone().unwrap_or_default()).collect();
            let s = dir.join("seeds.jsonl");
            fs::write(&s, make_seeds(&types, 64).with_context(|| format!("{}: pass --seeds FILE", hs.id))?)?;
            s
        }
    };
    let sep = if cfg!(windows) { ";" } else { ":" };
    let name = i.runtime_name.clone().unwrap_or_else(|| hs.name.clone());
    let run = output(
        Command::new(java)
            .arg("-cp")
            .arg(format!("{}{sep}{classpath}", dir.display()))
            .arg("FastAnythingOracle")
            .arg(&i.class)
            .arg(&name)
            .arg(method_descriptor(hs)?)
            .arg(&seeds)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_RECORD_OUT", out)
            .env("FAST_ANYTHING_RECORD_META", out.with_extension("meta.json"))
            .env("FAST_ANYTHING_RECORD_LIMIT", limit.to_string())
            .stdin(Stdio::null()),
        "java",
    )?;
    ensure!(run.status.success(), "calling {} failed:\n{}", hs.id, tail(&combined(&run), 30));
    serde_json::from_str(&fs::read_to_string(out.with_extension("meta.json")).context("the recorder wrote nothing")?)
        .context("reading the recording summary")
}

/// `n` lines of made-up arguments for these parameter types; None when a type has no generator (maps).
pub(crate) fn make_seeds(types: &[String], n: usize) -> Option<String> {
    let mut x: u64 = 0x5EED_FA57;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    fn value(t: &str, rnd: &mut dyn FnMut() -> u64) -> Option<serde_json::Value> {
        use serde_json::json;
        let t = t.replace(' ', "").replace("java.lang.", "").replace("java.util.", "");
        if let Some(elem) = t.strip_suffix("[]").map(str::to_string).or_else(|| {
            let (raw, inner) = t.strip_suffix('>')?.split_once('<')?;
            ["List", "ArrayList", "Collection", "LinkedList"].contains(&raw).then(|| inner.to_string())
        }) {
            let len = (rnd() % 17) as usize;
            return (0..len).map(|_| value(&elem, rnd)).collect::<Option<Vec<_>>>().map(serde_json::Value::Array);
        }
        let r = rnd();
        // small numbers most of the time, the type's whole range sometimes
        let wide = r.is_multiple_of(8);
        Some(match t.as_str() {
            "int" | "Integer" => json!(if wide { r as i32 } else { (r % 2001) as i32 - 1000 }),
            "long" | "Long" => json!(if wide { r as i64 } else { (r % 2001) as i64 - 1000 }),
            "short" | "Short" => json!(r as i16),
            "byte" | "Byte" => json!(r as i8),
            "double" | "Double" | "float" | "Float" => {
                json!(if wide { (r as i64) as f64 / 1e6 } else { ((r % 2_000_001) as f64 - 1_000_000.0) / 1000.0 })
            }
            "boolean" | "Boolean" => json!(r.is_multiple_of(2)),
            "String" => json!((0..r % 21).map(|k| (b'a' + ((r >> k) % 26) as u8) as char).collect::<String>()),
            _ => return None,
        })
    }
    let mut out = String::new();
    for _ in 0..n {
        let args: Vec<serde_json::Value> = types.iter().map(|t| value(t, &mut rnd)).collect::<Option<_>>()?;
        out.push_str(&serde_json::to_string(&args).ok()?);
        out.push('\n');
    }
    Some(out)
}

// ------------------------------------------------------------------ Forge mods: Mixins

/// A mod's Mixin setup: the config file, its package, and the source folder that package lives in.
struct Mod {
    config: PathBuf,
    package: String,
    src: PathBuf,
}

fn find_mod(dir: &Path) -> Result<Mod> {
    let mut configs = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for p in entries.flatten().map(|e| e.path()) {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if p.is_dir() && !name.starts_with('.') && !["build", "target", "out"].contains(&name.as_str()) {
                stack.push(p);
            } else if name.ends_with(".mixins.json") {
                configs.push(p);
            }
        }
    }
    configs.sort();
    // shortcut: the first config whose package folder exists; a mod with several configs gets the first
    for config in configs {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&config)?)
            .with_context(|| format!("reading {}", config.display()))?;
        let Some(package) = v["package"].as_str() else { continue };
        let rel = package.replace('.', "/");
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            if d.join(&rel).is_dir() && !d.starts_with(config.parent().unwrap_or(dir)) {
                return Ok(Mod { config, package: package.to_string(), src: d });
            }
            let Ok(entries) = fs::read_dir(&d) else { continue };
            for p in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if !name.starts_with('.') && !["build", "target", "out", "resources"].contains(&name.as_str()) {
                    stack.push(p);
                }
            }
        }
    }
    bail!("no *.mixins.json with a matching source package under {}", dir.display())
}

/// Where fast-anything's own classes go in the mod: next to the Mixin package, never inside it.
fn helper_package(m: &Mod) -> String {
    match m.package.rsplit_once('.') {
        Some((parent, _)) => format!("{parent}.fastanything"),
        None => "fastanything".into(),
    }
}

fn write_class(m: &Mod, package: &str, name: &str, text: &str) -> Result<PathBuf> {
    let dir = m.src.join(package.replace('.', "/"));
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{name}.java"));
    fs::write(&file, text)?;
    Ok(file)
}

fn remove_class(m: &Mod, package: &str, name: &str) -> Result<()> {
    let dir = m.src.join(package.replace('.', "/"));
    let file = dir.join(format!("{name}.java"));
    if file.exists() {
        fs::remove_file(file)?;
    }
    // the helper package exists only for fast-anything: leave no empty folder behind (fails, harmlessly, if not empty)
    if package != m.package {
        let _ = fs::remove_dir(&dir);
    }
    Ok(())
}

/// Adds or removes a Mixin class name in the config's "mixins" list, on a line of its own, leaving the rest of
/// the file as it is.
fn register(m: &Mod, class: &str, on: bool) -> Result<()> {
    let text = fs::read_to_string(&m.config)?;
    let entry = format!("\"{class}\"");
    let text = if on {
        if text.contains(&entry) {
            return Ok(());
        }
        let at = text.find("\"mixins\"").context("the Mixin config has no \"mixins\" list")?;
        let open = at + text[at..].find('[').context("the Mixin config's \"mixins\" isn't a list")? + 1;
        let empty = text[open..].trim_start().starts_with(']');
        format!("{}\n    {entry}{}{}", &text[..open], if empty { "\n  " } else { "," }, &text[open..])
    } else {
        // Undo the extra indentation inserted into an initially empty list.
        let only = format!("[\n    {entry}\n  ");
        if let Some((before, after)) = text.split_once(&only)
            && after.trim_start().starts_with(']')
        {
            fs::write(&m.config, format!("{before}[{after}"))?;
            return Ok(());
        }
        let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
        let Some(i) = lines.iter().position(|l| l.trim().trim_end_matches(',') == entry) else {
            ensure!(
                !text.contains(&entry),
                "{class} isn't on a line of its own in {}: remove it by hand",
                m.config.display()
            );
            return Ok(());
        };
        let last = !lines[i].trim_end().ends_with(',');
        lines.remove(i);
        // it was the list's last entry: the one before it loses its comma
        if last && i > 0 && lines[i - 1].trim_end().ends_with(',') {
            let l = &lines[i - 1];
            let cut = l.trim_end().len() - 1;
            lines[i - 1] = format!("{}{}", &l[..cut], &l[cut + 1..]);
        }
        lines.concat()
    };
    fs::write(&m.config, text)?;
    Ok(())
}

fn boxed(t: &str) -> String {
    match t {
        "int" => "Integer".into(),
        "long" => "Long".into(),
        "double" => "Double".into(),
        "float" => "Float".into(),
        "short" => "Short".into(),
        "byte" => "Byte".into(),
        "boolean" => "Boolean".into(),
        "char" => "Character".into(),
        t => t.into(),
    }
}

/// The parts a Mixin on the hotspot needs: its params as declared, their names, the casts back from Object[].
struct Sig {
    params: String,
    names: String,
    casts: String,
    ret: String,
    boxed: String,
    target: String,
    method: String,
}

fn sig(ctx: &Ctx, hs: &Hotspot) -> Result<Sig> {
    let i = info(ctx, hs);
    let name = i.runtime_name.clone().unwrap_or_else(|| hs.name.clone());
    let types: Vec<String> =
        hs.params.iter().map(|p| p.annotation.clone().unwrap_or_else(|| "Object".into())).collect();
    let ret = hs.returns.clone().unwrap_or_else(|| "Object".into());
    Ok(Sig {
        params: types.iter().enumerate().map(|(k, t)| format!("{t} p{k}")).collect::<Vec<_>>().join(", "),
        names: (0..types.len()).map(|k| format!("p{k}")).collect::<Vec<_>>().join(", "),
        casts: types.iter().enumerate().map(|(k, t)| format!("({t}) a[{k}]")).collect::<Vec<_>>().join(", "),
        boxed: boxed(&ret),
        ret,
        target: i.class.clone(),
        method: format!("{name}{}", method_descriptor(hs)?),
    })
}

fn mixin_class(kind: &str, hs: &Hotspot) -> String {
    format!("FastAnything{kind}_{}", util::slug(&hs.id))
}

const MIXIN_IMPORTS: &str = "import java.util.*;\nimport org.spongepowered.asm.mixin.Mixin;\nimport org.spongepowered.asm.mixin.Shadow;\nimport org.spongepowered.asm.mixin.injection.At;\nimport org.spongepowered.asm.mixin.injection.Inject;\nimport org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;\n";

/// `fast-anything mixin ID --mod DIR`: put a recorder for the hotspot into a Forge mod (or take it out again).
pub fn recorder(root: &Path, id: &str, mod_dir: &Path, remove: bool) -> Result<String> {
    let ctx = Ctx::open(root)?;
    let hs = ctx.state.hotspots.iter().find(|h| h.id == id).with_context(|| format!("{id} isn't in the last scan"))?;
    ensure!(hs.portable(), "{id} can't be ported: {}", hs.blockers.join("; "));
    let m = find_mod(mod_dir)?;
    let helper = helper_package(&m);
    let class = mixin_class("Rec", hs);
    if remove {
        remove_class(&m, &m.package, &class)?;
        register(&m, &class, false)?;
        // the recorder class is shared: keep it while another recorder Mixin is in the mod
        let others = fs::read_dir(m.src.join(m.package.replace('.', "/")))?
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("FastAnythingRec_"));
        if !others {
            remove_class(&m, &helper, "FastAnythingRec")?;
        }
        return Ok(format!("took the recorder for {id} out of {}", mod_dir.display()));
    }
    let s = sig(&ctx, hs)?;
    let rec = java::REC
        .replace("/*PACKAGE*/", &format!("package {helper};"))
        .replace("/*ID*/", "the methods the fast-anything Mixins in this mod record")
        .replace("/*JSON*/", java::JSON);
    write_class(&m, &helper, "FastAnythingRec", &rec)?;
    let text = format!(
        "package {pkg};\n\nimport {helper}.FastAnythingRec;\n{MIXIN_IMPORTS}\n\
         // fast-anything: records calls to {id}. Generated; remove with  fast-anything mixin {id} --mod DIR --remove\n\
         @Mixin(targets = \"{target}\", remap = false)\n\
         public abstract class {class} {{\n\
         \x20   @Shadow\n\
         \x20   private static {ret} {name}({params}) {{\n        throw new AssertionError();\n    }}\n\n\
         \x20   @SuppressWarnings(\"unchecked\")\n\
         \x20   @Inject(method = \"{method}\", at = @At(\"HEAD\"), cancellable = true)\n\
         \x20   private static void fa$record({params}{comma}CallbackInfoReturnable<{boxed}> cir) {{\n\
         \x20       if (!FastAnythingRec.inside) cir.setReturnValue(({boxed}) FastAnythingRec.record(new Object[] {{{names}}}, a -> {name}({casts})));\n\
         \x20   }}\n}}\n",
        pkg = m.package,
        target = s.target,
        ret = s.ret,
        name = s.method.split('(').next().unwrap_or_default(),
        params = s.params,
        comma = if s.params.is_empty() { "" } else { ", " },
        method = s.method,
        boxed = s.boxed,
        names = s.names,
        casts = s.casts,
    );
    write_class(&m, &m.package, &class, &text)?;
    register(&m, &class, true)?;
    let calls = ctx.fast.join("incoming").join(format!("{}.jsonl", util::slug(id)));
    fs::create_dir_all(calls.parent().unwrap_or(&ctx.fast))?;
    Ok(format!(
        "added {class} to {}. Build the mod, then run the server with\n    FAST_ANYTHING_RECORD_OUT={}\n    FAST_ANYTHING_RECORD_META={}\n  and stop it normally (the calls are written when the JVM exits). Then:\n    fast-anything port {id} --calls {}\n    fast-anything mixin {id} --mod {} --remove",
        mod_dir.display(),
        util::forward_slashes(&calls),
        util::forward_slashes(&calls.with_extension("meta.json")),
        util::forward_slashes(&calls),
        mod_dir.display(),
    ))
}

/// `enable` for a port with a mod: the bridge and a Mixin that calls it, in the mod.
pub fn enable(ctx: &Ctx, port: &Port, hs: &Hotspot, mod_dir: &Path) -> Result<()> {
    let m = find_mod(mod_dir)?;
    let helper = helper_package(&m);
    let bridge = format!("FastAnything_{}", util::slug(&port.id));
    let (_, lib) = port.lang.artifact(&port.ext);
    let lib = util::forward_slashes(&ctx.lib_dir().join(lib));
    let s = sig(ctx, hs)?;
    let text = java::BRIDGE
        .replace("/*PACKAGE*/", &format!("package {helper};"))
        .replace("/*IMPORTS*/", "import java.util.*;")
        .replace("/*CLASS*/", &bridge)
        .replace("/*RET*/", &s.ret)
        .replace("/*LIB*/", &serde_json::to_string(&lib)?)
        .replace("/*ID*/", &port.id)
        .replace("/*JSON*/", java::JSON);
    write_class(&m, &helper, &bridge, &text)?;
    let class = mixin_class("Port", hs);
    let text = format!(
        "package {pkg};\n\nimport {helper}.{bridge};\n{MIXIN_IMPORTS}\n\
         // fast-anything: runs {id} in Rust. Generated; remove with  fast-anything disable {id}\n\
         @Mixin(targets = \"{target}\", remap = false)\n\
         public abstract class {class} {{\n\
         \x20   @SuppressWarnings(\"unchecked\")\n\
         \x20   @Inject(method = \"{method}\", at = @At(\"HEAD\"), cancellable = true)\n\
         \x20   private static void fa$port({params}{comma}CallbackInfoReturnable<{boxed}> cir) {{\n\
         \x20       if ({bridge}.ON) cir.setReturnValue(({boxed}) {bridge}.call(new Object[] {{{names}}}));\n\
         \x20   }}\n}}\n",
        pkg = m.package,
        id = port.id,
        target = s.target,
        method = s.method,
        params = s.params,
        comma = if s.params.is_empty() { "" } else { ", " },
        boxed = s.boxed,
        names = s.names,
    );
    write_class(&m, &m.package, &class, &text)?;
    register(&m, &class, true)
}

pub fn disable(port: &Port, hs: Option<&Hotspot>, mod_dir: &Path) -> Result<()> {
    let m = find_mod(mod_dir)?;
    remove_class(&m, &helper_package(&m), &format!("FastAnything_{}", util::slug(&port.id)))?;
    let class = match hs {
        Some(hs) => mixin_class("Port", hs),
        None => format!("FastAnythingPort_{}", util::slug(&port.id)),
    };
    remove_class(&m, &m.package, &class)?;
    register(&m, &class, false)
}

// ------------------------------------------------------------------ checking an existing Rust crate

/// The `[package] name` of a Cargo.toml.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && let Some(v) = line.strip_prefix("name").map(str::trim).and_then(|v| v.strip_prefix('='))
        {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Lets the port call an existing crate (Ferrocraft's own Rust) as a path dependency; returns what TASK.md adds.
pub fn use_crate(port_dir: &Path, krate: &Path) -> Result<String> {
    let manifest = krate.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).with_context(|| format!("no Cargo.toml in {}", krate.display()))?;
    let name = package_name(&text).with_context(|| format!("{} has no [package] name", manifest.display()))?;
    let toml = port_dir.join("Cargo.toml");
    let ours = fs::read_to_string(&toml)?;
    let dep = format!("{name} = {{ path = {} }}\n", serde_json::to_string(&util::forward_slashes(krate))?);
    if !ours.contains(&dep) {
        fs::write(&toml, ours.replacen("[dependencies]\n", &format!("[dependencies]\n{dep}"), 1))?;
    }
    Ok(format!(
        "\n## Call `{name}`, don't re-implement it\n\n\
         This port checks `{name}` ({path}) against the Java original. Write `src/port.rs` as a thin adapter: convert \
         the arguments, call the matching function in `{name}`, convert its answer back. Don't copy the Java logic into \
         the adapter. `{name}` is work in progress: when verify finds a mismatch, that's a finding about `{name}`, so fix \
         it there (or write it down), never by special-casing it here. If `{name}` has no matching function yet, say so \
         and stop.\n",
        path = util::forward_slashes(krate),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crate_name_and_its_dependency() {
        assert_eq!(package_name("[workspace]\nname = \"no\"\n[package]\nname = \"jrt\"\n").as_deref(), Some("jrt"));
        let dir = std::env::temp_dir().join(format!("fa-use-crate-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dep")).unwrap();
        fs::create_dir_all(dir.join("port")).unwrap();
        fs::write(dir.join("dep/Cargo.toml"), "[package]\nname = \"jrt\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(dir.join("port/Cargo.toml"), "[package]\nname = \"p\"\n\n[dependencies]\nserde_json = \"1\"\n")
            .unwrap();
        let note = use_crate(&dir.join("port"), &dir.join("dep")).unwrap();
        let toml = fs::read_to_string(dir.join("port/Cargo.toml")).unwrap();
        assert!(toml.contains("[dependencies]\njrt = { path = ") && note.contains("`jrt`"), "{toml}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mappings_from_forge_tsv_and_two_columns() {
        let tsv = "srg\tkind\towner\tmojang\tdesc\nm_207386_\tmethod\tnet/minecraft/A\tcompute\t(D)D\n";
        assert_eq!(read_mappings(tsv).get("m_207386_").map(String::as_str), Some("compute"));
        assert_eq!(read_mappings("m_1_\tfoo\n").get("m_1_").map(String::as_str), Some("foo"));
        let back = reverse_mappings(tsv);
        assert_eq!(
            back.get(&("net/minecraft/A".into(), "compute".into(), "(D)D".into())).map(String::as_str),
            Some("m_207386_")
        );
        assert!(reverse_mappings("m_1_\tfoo\n").is_empty());
    }

    #[test]
    fn descriptors() {
        assert_eq!(descriptor_of("int[]").as_deref(), Some("[I"));
        assert_eq!(descriptor_of("List<String>").as_deref(), Some("Ljava/util/List;"));
        assert_eq!(descriptor_of("java.lang.String").as_deref(), Some("Ljava/lang/String;"));
        assert_eq!(descriptor_of("BlockState"), None);
    }

    #[test]
    fn seeds_follow_the_types() {
        let s = make_seeds(&["int".into(), "double[]".into(), "String".into()], 5).unwrap();
        assert_eq!(s.lines().count(), 5);
        for l in s.lines() {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            assert!(v[0].is_i64() && v[1].is_array() && v[2].is_string(), "{l}");
        }
        assert!(make_seeds(&["Map<String,Integer>".into()], 1).is_none());
    }

    /// Protobuf by hand: a spark profile with one thread, root A.run (10 ms) calling B.hot (7 ms).
    #[test]
    fn reads_a_spark_profile() {
        fn varint(mut x: u64, out: &mut Vec<u8>) {
            while x >= 0x80 {
                out.push((x as u8) | 0x80);
                x >>= 7;
            }
            out.push(x as u8);
        }
        fn bytes(field: u64, body: &[u8], out: &mut Vec<u8>) {
            varint(field << 3 | 2, out);
            varint(body.len() as u64, out);
            out.extend_from_slice(body);
        }
        fn node(class: &str, method: &str, ms: f64, kids: &[u64]) -> Vec<u8> {
            let mut n = Vec::new();
            bytes(3, class.as_bytes(), &mut n);
            bytes(4, method.as_bytes(), &mut n);
            bytes(8, &ms.to_le_bytes(), &mut n);
            let mut k = Vec::new();
            for &c in kids {
                varint(c, &mut k);
            }
            if !kids.is_empty() {
                bytes(9, &k, &mut n);
            }
            n
        }
        let mut thread = Vec::new();
        bytes(3, &node("a.A", "run", 10.0, &[1]), &mut thread);
        bytes(3, &node("b.B", "hot", 7.0, &[]), &mut thread);
        bytes(5, &[0], &mut thread);
        let mut file = Vec::new();
        bytes(2, &thread, &mut file);
        let (total, mut frames, edges) = read_spark(&file).unwrap();
        frames.sort_by(|a, b| a.class.cmp(&b.class));
        assert_eq!(total, 10.0);
        assert_eq!((frames[0].own, frames[0].incl), (3.0, 10.0));
        assert_eq!((frames[1].method.as_str(), frames[1].own, frames[1].incl), ("hot", 7.0, 7.0));
        assert_eq!(edges.values().copied().collect::<Vec<_>>(), [7.0]);
    }

    #[test]
    fn registers_and_unregisters_a_mixin() {
        let dir = std::env::temp_dir().join(format!("fa-mixin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/sr/perf/mixin")).unwrap();
        fs::create_dir_all(dir.join("resources")).unwrap();
        let original = "{\n  \"package\": \"sr.perf.mixin\",\n  \"mixins\": [\n    \"A\",\n    \"B\"\n  ]\n}\n";
        fs::write(dir.join("resources/x.mixins.json"), original).unwrap();
        let m = find_mod(&dir).unwrap();
        assert_eq!(m.src, dir.join("src"));
        assert_eq!(helper_package(&m), "sr.perf.fastanything");
        let empty = r#"{"package":"sr.perf.mixin","mixins":[]}"#;
        fs::write(&m.config, empty).unwrap();
        write_class(&m, &m.package, "Only", "// generated").unwrap();
        register(&m, "Only", true).unwrap();
        remove_class(&m, &m.package, "Only").unwrap();
        register(&m, "Only", false).unwrap();
        assert_eq!(fs::read_to_string(&m.config).unwrap(), empty);
        assert!(find_mod(&dir).is_ok());
        fs::write(&m.config, original).unwrap();
        register(&m, "FastAnythingPort_x", true).unwrap();
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&m.config).unwrap()).unwrap();
        assert_eq!(v["mixins"], serde_json::json!(["FastAnythingPort_x", "A", "B"]));
        register(&m, "FastAnythingPort_x", false).unwrap();
        assert_eq!(fs::read_to_string(&m.config).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }
}
