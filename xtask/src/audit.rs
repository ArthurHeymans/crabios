//! Abort-path audit of the BIOS runtime.
//!
//! Everything that can run while a real-mode program calls into crabios is
//! found by walking the call graph from `crabios_dispatch` in the release
//! image's disassembly:
//!
//! - direct calls and jumps;
//! - functions whose address reachable code materializes (`lea`/`mov $imm`);
//! - function pointers inside data objects (vtables, closure shims) that
//!   reachable code references;
//! - for indirect calls through trait objects created during initialization
//!   (and so never referenced by reachable code), every implementation of the
//!   traits listed in [`RUNTIME_TRAITS`].
//!
//! The last rule is a model, not a proof: a new trait object used by the BIOS
//! runtime must be added to [`RUNTIME_TRAITS`].
//!
//! An *abort site* is a `ud2` (what panics compile to under
//! `-C panic=immediate-abort`) or a call to a panic entry point. Reachable
//! abort sites must be listed in `xtask/panic-audit-allowlist.txt` with their
//! count and a reason. The audit fails on unlisted functions, on counts above
//! the listed ones, and on stale entries, so the list always describes the
//! current binary exactly. Aborts are reported by crabios's IDT instead of
//! resetting the machine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::elf::Elf;

const ROOT: &str = "crabios_core::dispatch::crabios_dispatch";

/// Traits whose objects are created during init and called at runtime.
const RUNTIME_TRAITS: &[&str] = &[
    " as crabefi_drivers::drivers::block::BlockDevice>::",
    " as crabefi_drivers::dma::PageAllocator>::",
    " as crabefi_drivers::platform::DebugOutput>::",
    " as crabefi_drivers::drivers::keyboard_common::KeyboardDevice>::",
    " as crabefi_drivers::drivers::storage::Driver>::",
    " as core::future::future::Future>::poll",
    " as log::Log>::",
    " as core::fmt::Write>::",
    " as core::fmt::Display>::fmt",
    " as core::fmt::Debug>::fmt",
    " as core::fmt::LowerHex>::fmt",
];

const PANIC_TARGETS: &[&str] = &[
    "rust_begin_unwind",
    "core::panicking::",
    "core::option::unwrap_failed",
    "core::option::expect_failed",
    "core::result::unwrap_failed",
    "core::slice::index::",
    "len_mismatch_fail",
    "handle_alloc_error",
    "__rust_alloc_error_handler",
];

struct Function {
    name: String,
    aborts: usize,
    direct: BTreeSet<u64>,
    refs: BTreeSet<u64>,
    indirect: bool,
}

fn parse_hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).ok()
}

fn clean_name(name: &str) -> String {
    // LTO may suffix local symbols with `.llvm.<digits>`.
    match name.find(".llvm.") {
        Some(i) => name[..i].to_string(),
        None => name.to_string(),
    }
}

fn disassemble(elf_path: &Path) -> BTreeMap<u64, Function> {
    let out = Command::new("objdump")
        .args(["-d", "--demangle", "--no-show-raw-insn", "-M", "att"])
        .arg(elf_path)
        .output()
        .expect("failed to run objdump");
    assert!(
        out.status.success(),
        "objdump failed on {}",
        elf_path.display()
    );
    let text = String::from_utf8_lossy(&out.stdout);

    let mut funcs: BTreeMap<u64, Function> = BTreeMap::new();
    let mut cur: Option<u64> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_suffix(">:")
            && let Some((addr, name)) = rest.split_once(" <")
            && let Some(addr) = parse_hex(addr)
        {
            funcs.insert(
                addr,
                Function {
                    name: clean_name(name),
                    aborts: 0,
                    direct: BTreeSet::new(),
                    refs: BTreeSet::new(),
                    indirect: false,
                },
            );
            cur = Some(addr);
            continue;
        }
        let (Some(f), Some((_, insn))) =
            (cur.and_then(|a| funcs.get_mut(&a)), line.split_once(":\t"))
        else {
            continue;
        };
        let insn = insn.trim();
        let mnemonic = insn.split_whitespace().next().unwrap_or("");
        if mnemonic == "ud2" {
            f.aborts += 1;
            continue;
        }
        let is_branch = mnemonic.starts_with('j') || mnemonic.starts_with("call");
        let operands = insn[mnemonic.len()..].trim();
        if is_branch && operands.starts_with('*') {
            f.indirect = true;
        } else if is_branch
            && let Some(target) = operands.split_whitespace().next().and_then(parse_hex)
        {
            if mnemonic.starts_with("call") && PANIC_TARGETS.iter().any(|t| operands.contains(t)) {
                f.aborts += 1;
            }
            f.direct.insert(target);
        }
        // `# addr <sym>` comments (RIP-relative operands) and `$imm` operands.
        if let Some((_, comment)) = insn.split_once('#')
            && let Some(addr) = comment.split_whitespace().next().and_then(parse_hex)
        {
            f.refs.insert(addr);
        }
        for tok in operands.split([',', ' ', '(']) {
            if let Some(imm) = tok.strip_prefix("$0x").and_then(parse_hex)
                && imm >= 0x10_0000
            {
                f.refs.insert(imm);
            }
        }
    }
    funcs
}

/// Reachable functions with abort sites: name -> count.
fn reachable_aborts(elf_path: &Path) -> (usize, BTreeMap<String, usize>) {
    let funcs = disassemble(elf_path);
    let elf = Elf::parse(&fs::read(elf_path).expect("read ELF"));
    let starts: Vec<u64> = funcs.keys().copied().collect();
    let containing = |addr: u64| -> Option<u64> {
        let i = starts.partition_point(|&s| s <= addr);
        (i > 0).then(|| starts[i - 1])
    };
    let trait_impls: Vec<u64> = funcs
        .iter()
        .filter(|(_, f)| RUNTIME_TRAITS.iter().any(|t| f.name.contains(t)))
        .map(|(&a, _)| a)
        .collect();

    let root = funcs
        .iter()
        .find(|(_, f)| f.name == ROOT)
        .map(|(&a, _)| a)
        .unwrap_or_else(|| panic!("audit root {ROOT} not found"));

    let mut seen = BTreeSet::new();
    let mut seen_data = BTreeSet::new();
    let mut traits_added = false;
    let mut stack = vec![root];
    while let Some(addr) = stack.pop() {
        if !seen.insert(addr) {
            continue;
        }
        let f = &funcs[&addr];
        stack.extend(f.direct.iter().filter_map(|&t| containing(t)));
        for &r in &f.refs {
            if funcs.contains_key(&r) {
                stack.push(r);
            } else if let Some((start, data)) = elf.object_at(r)
                && seen_data.insert(start)
            {
                for word in data.as_chunks::<8>().0 {
                    let p = u64::from_le_bytes(*word);
                    if funcs.contains_key(&p) {
                        stack.push(p);
                    }
                }
            }
        }
        if f.indirect && !traits_added {
            traits_added = true;
            stack.extend(&trait_impls);
        }
    }

    let mut aborts = BTreeMap::new();
    for a in &seen {
        let f = &funcs[a];
        if f.aborts > 0 {
            *aborts.entry(f.name.clone()).or_insert(0) += f.aborts;
        }
    }
    (seen.len(), aborts)
}

/// Parse `<count> <function>  # reason` lines.
fn read_allowlist(path: &Path) -> HashMap<String, usize> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut map = HashMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (entry, reason) = line
            .split_once("  # ")
            .unwrap_or_else(|| panic!("{}:{}: missing `  # reason`", path.display(), n + 1));
        assert!(
            !reason.trim().is_empty(),
            "{}:{}: empty reason",
            path.display(),
            n + 1
        );
        let (count, name) = entry.trim().split_once(' ').unwrap_or_else(|| {
            panic!(
                "{}:{}: expected `<count> <function>`",
                path.display(),
                n + 1
            )
        });
        let count = count
            .parse()
            .unwrap_or_else(|_| panic!("{}:{}: bad count", path.display(), n + 1));
        map.insert(name.trim().to_string(), count);
    }
    map
}

pub fn run(elf_path: &Path, allowlist_path: &Path) {
    let (reachable, aborts) = reachable_aborts(elf_path);
    let allowed = read_allowlist(allowlist_path);

    let mut problems = Vec::new();
    for (name, &count) in &aborts {
        match allowed.get(name) {
            None => problems.push(format!("NEW      {count} {name}")),
            Some(&max) if count > max => {
                problems.push(format!("MORE     {count} (allowlist {max}) {name}"))
            }
            Some(&max) if count < max => {
                problems.push(format!("FEWER    {count} (allowlist {max}) {name}"))
            }
            Some(_) => {}
        }
    }
    for name in allowed.keys() {
        if !aborts.contains_key(name) {
            problems.push(format!("STALE    {name}"));
        }
    }

    let total: usize = aborts.values().sum();
    println!(
        "==> Abort audit: {reachable} functions reachable from {ROOT}; \
         {total} abort sites in {} functions",
        aborts.len(),
    );
    if !problems.is_empty() {
        problems.sort();
        panic!(
            "BIOS runtime abort audit FAILED; update the code or {}:\n{}",
            allowlist_path.display(),
            problems.join("\n")
        );
    }
    println!(
        "==> Abort audit PASSED: every reachable abort site is listed in {}",
        allowlist_path.display()
    );
}
