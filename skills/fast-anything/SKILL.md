---
name: fast-anything
description: Speed up a slow Python, Node.js/TypeScript, Ruby, Java, Kotlin, Go, PHP, C, C++, CUDA, Swift, C#, R or PowerShell app by porting its hottest pure functions to Rust and proving each port gives the same results on real recorded calls. Use when the user wants their Python code faster, asks about hot paths or profiling, or says "rewrite the slow part in Rust".
---

# fast-anything

The `fast-anything` CLI measures, records, builds, checks and swaps. You write the Rust.
(The same steps are MCP tools: `fast_scan`, `fast_port`, `fast_verify`, `fast_enable`, `fast_bench`, `fast_report`; `fast_languages` and `fast_doctor` say what it speaks and what is installed.)

## Loop

1. **Scan**: `fast-anything scan -- python app.py`, using the command the user runs their app with
   (a representative workload, not the test suite). Pick the top function marked "port it".
   Skip anything under 2% of the run: porting it can't make a visible difference. A row marked
   "time is in callees/I/O" has a high total but under 2% self time: the run waits on a database,
   the network or a library, which a port can't speed up.
2. **Port**: `fast-anything port <id>`. It re-runs the app, records up to 500 real calls, and creates
   `.fast/ports/<id>/` with a stub and a `TASK.md`. Read TASK.md fully: it names the editable file and can
   contain real argument and return values from the workload. If the workload has sensitive data, record with a
   representative workload using synthetic or sanitized values.
3. **Write the Rust** in the editable file TASK.md names (`src/lib.rs` for Python and JavaScript/TypeScript, `src/port.rs` for every other language; the other file is generated glue):
   - Same semantics: Unicode code points (`.chars()`), except that JavaScript, Java, Kotlin, C# and PowerShell count UTF-16 units (`encode_utf16()`) and Swift iterates grapheme clusters (follow the language note in TASK.md); integer ranges, float operation order, error cases.
   - Fast: borrow, no needless allocation, ASCII fast paths, `with_capacity`.
   - Keep the function and module names. Run `cargo check` in the crate.
4. **Verify**: `fast-anything verify <id>` builds in release mode and replays every recorded call.
   On mismatch, read the failing call, fix, verify again. Never edit the recordings.
5. **Enable**: `fast-anything enable <id>`, then `fast-anything bench` and `fast-anything report`.
6. Tell the user the end-to-end speedup, the per-call speedup, and how to undo
   (`fast-anything disable <id>`, or `FAST_ANYTHING_DISABLE=1` for a single run).

## Java you don't launch yourself (modded servers, jars, decompiled sources)

This build runs on **JDK 21+** (Maven, Gradle, Kotlin; `java App.java` needs 22+) with no `--enable-preview`.
For code fast-anything can't start, such as a Forge server:

1. **Scan from a recording you already have**:
   `fast-anything scan --profile server.jfr --sources DIR [--sources DIR...] [--mappings srg-mojang.tsv]`.
   It takes `.jfr` (streamed, so multi-GB files are fine) and `.sparkprofile`. Pass the folders in the order
   the runtime loads them (Forge-patched classes before vanilla); the first folder with a class wins.
   `--mappings` turns SRG names (`m_14019_`) into the names in decompiled sources. It never touches the server.
   Add a method no profile shows with `--method pkg.Class.method`. Overloads get `:line` in their id.
2. **Record calls** (pick one):
   - Straight from the jar, no app: `fast-anything port <id> --classpath JARS [--seeds args.jsonl]`
     (made-up arguments from the types when no seeds; edge cases are derived either way).
   - On a real server: `fast-anything mixin <id> --mod MODDIR` adds a recorder Mixin to a Forge mod
     (`remap = false`, SRG names). Build the mod, run the server or bench with the two `FAST_ANYTHING_RECORD_*`
     variables it prints, stop it normally, then `fast-anything port <id> --calls FILE --mixin MODDIR`, and
     `fast-anything mixin <id> --mod MODDIR --remove`.
3. **Switch on in a mod**: with `--mixin MODDIR` on `port`, `enable`/`disable` write and remove a Mixin and the
   bridge in that mod instead of editing sources. Rebuild the mod. `FAST_ANYTHING_LIB_DIR` points the bridge at the
   port's library on another machine.
4. **Check an existing Rust reimplementation** (e.g. Ferrocraft) instead of writing a port:
   `fast-anything port <id> --classpath JARS --use-crate PATH/TO/CRATE`, write `src/port.rs` as a thin adapter
   calling that crate, then `verify`. A mismatch is a finding about that crate; don't hide it in the adapter.

Expect most hot game code to be blocked (instance methods, world objects). The bridge costs microseconds per
call, so a tiny method called millions of times (e.g. `Mth.lerp3`) verifies as slower: say so instead of
`enable --force`.

## Don't

- Don't edit the original Python function: the block appended to its module does the swap.
- Don't enable a port that hasn't passed verify.
- If a function shows ✗ (I/O, randomness, globals, lives in the entry script), say why it can't be ported yet.
  Suggest moving pure logic into its own module when that's the blocker.
