"""native_ir_abi_check.py - check that every direct call to an internal function (@X_impl / @X_fast / @X_blk / @X_pre / @X_own /
@X_str / @X_tup) in a generated
LLVM IR module matches the function's definition (return type and every argument type).

    python scripts/native_ir_abi_check.py <file.ll> [<file.ll> ...]

Driven by scripts/check_native_ir_abi.ps1 (native_object_access_plan.md 4-1). LLVM accepts a mismatched direct
call through an opaque pointer, so a codegen bug here does not fail clang; it reads garbage at run time
(task 3-2 hit this as `float * None`). Exit code 1 if any mismatch is found.
Return types may be aggregates (`{ i64, double }`, `{ i64, { ptr, i64 } }`: the status pair of object_memory_plan.md 4-1).
A run that finds no internal function at all is reported (a pattern that stopped matching would otherwise pass vacuously).
"""
import re
import sys

TYPE = r'(\{(?:[^{}]|\{[^{}]*\})*\}|\S+)'
KINDS = r'(?:impl|fast|blk|pre|own|str|tup)'
DEF = re.compile(r'^define\s+(?:internal\s+|dllexport\s+)?' + TYPE + r'\s+@([\w$.]+_' + KINDS + r')\((.*)\)[^{]*\{')
CALL = re.compile(r'call\s+' + TYPE + r'\s+@([\w$.]+_' + KINDS + r')\((.*)\)')


def split_args(s):
    out, depth, cur = [], 0, ''
    for ch in s:
        if ch in '([{':
            depth += 1
        elif ch in ')]}':
            depth -= 1
        if ch == ',' and depth == 0:
            out.append(cur.strip())
            cur = ''
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    return out


def arg_type(a):
    if a.startswith('{'):
        depth = 0
        for i, ch in enumerate(a):
            depth += {'{': 1, '}': -1}.get(ch, 0)
            if depth == 0:
                return ' '.join(a[:i + 1].split())
    return a.split()[0] if a else ''


bad = 0
total_defs = 0
for path in sys.argv[1:]:
    text = open(path, encoding='utf-8', errors='replace').read().splitlines()
    defs = {}
    for line in text:
        m = DEF.match(line)
        if m:
            defs[m.group(2)] = (' '.join(m.group(1).split()), [arg_type(a) for a in split_args(m.group(3))])
    total_defs += len(defs)
    calls = 0
    for n, line in enumerate(text, 1):
        m = CALL.search(line)
        if not m:
            continue
        calls += 1
        ret, name, args = ' '.join(m.group(1).split()), m.group(2), [arg_type(a) for a in split_args(m.group(3))]
        if name not in defs:
            print(f'{path}:{n}: call to undefined {name}')
            bad += 1
            continue
        dret, dargs = defs[name]
        if ret != dret or args != dargs:
            print(f'{path}:{n}: {name}: call {ret}({", ".join(args)}) vs define {dret}({", ".join(dargs)})')
            bad += 1
    print(f'{path}: {len(defs)} internal function(s), {calls} direct call(s)')
if sys.argv[1:] and total_defs == 0:
    print('ABI-CHECK: no internal function found in any module (did the patterns stop matching?)')
    bad += 1
print(f'ABI-CHECK: {bad} mismatch(es)')
sys.exit(1 if bad else 0)
