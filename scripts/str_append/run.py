"""Runner of scripts/str_append_bench.ps1 (speed_plan.md 2-32).

run.py time <rounds> <label=exe> ...    ns per append for each final length, next to CPython (medians)
run.py memory <label=exe> ...           peak working set (MB) when joined strings are kept (Windows only)

Every exe compiles the modules itself (a .arc holds the code of the exe that made it). The work folder is in %TEMP%.
"""
import ctypes
import ctypes.wintypes as wintypes
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile

BENCH_DIR = pathlib.Path(__file__).resolve().parent
REPO_DIR = BENCH_DIR.parent.parent
WORK_DIR = pathlib.Path(tempfile.gettempdir()) / "arrow_str_append"
TIMEOUT_SEC = 300


class MemoryCounters(ctypes.Structure):
    """PROCESS_MEMORY_COUNTERS of the Windows API; `peak_working_set` (bytes) is the only field that is read."""
    _fields_ = [("size", wintypes.DWORD), ("faults", wintypes.DWORD)] + [(name, ctypes.c_size_t) for name in (
        "peak_working_set", "working_set", "peak_paged", "paged", "peak_nonpaged", "nonpaged", "pagefile", "peak_pagefile")]


def prepare(exes: dict[str, str], module: str, main_file: str) -> dict[tuple[str, str], pathlib.Path]:
    """Makes one folder per exe and mode, and compiles `module` in the native ones.

    exes: label -> path of the exe. module / main_file: names of the Arrow files in this directory.
    Returns {(label, mode): folder}. Example: prepare({"cur": "arrow.exe"}, "acc_core.ar", "acc_bench.ar")
    """
    folders: dict[tuple[str, str], pathlib.Path] = {}
    for label, exe in exes.items():
        for mode in ("native", "vm"):
            folder = WORK_DIR / f"{label}_{mode}"
            shutil.rmtree(folder, ignore_errors=True)
            folder.mkdir(parents=True)
            for name in (module, main_file):
                shutil.copy(BENCH_DIR / name, folder)
            # the exe finds clang through llvm.path of the ar_config.json in its working directory (or on PATH)
            shutil.copy(REPO_DIR / "ar_config.json", folder)
            if mode == "native":
                compiled = subprocess.run([exe, "--compile", module], cwd=folder, capture_output=True, text=True,
                                          encoding="utf-8", errors="replace", timeout=TIMEOUT_SEC)
                if "embedded in" not in compiled.stdout + compiled.stderr:
                    sys.exit(f"{label}: no native code was made (is clang installed?)\n{compiled.stdout}{compiled.stderr}")
            folders[label, mode] = folder
    return folders


def run_time(rounds: int, exes: dict[str, str]) -> None:
    """Runs all the exes and CPython in turn (round 0 is discarded), prints the medians and checks the results.

    rounds: number of rounds that count. exes: label -> path of the exe. Example: run_time(5, {"cur": "arrow.exe"})
    """
    jobs = {f"{label}/{mode}": ([exes[label], "acc_bench.ar"], folder)
            for (label, mode), folder in prepare(exes, "acc_core.ar", "acc_bench.ar").items()}
    jobs["python"] = ([sys.executable, str(BENCH_DIR / "acc_bench.py")], WORK_DIR)
    times: dict[str, dict[str, list[float]]] = {}
    results: dict[str, set[str]] = {}
    for round_number in range(rounds + 1):
        for job, (argv, cwd) in jobs.items():
            finished = subprocess.run(argv, cwd=cwd, capture_output=True, text=True, encoding="utf-8",
                                      errors="replace", timeout=TIMEOUT_SEC)
            if finished.returncode != 0:
                sys.exit(f"FAILED {job} exit={finished.returncode}\n{(finished.stdout + finished.stderr)[-800:]}")
            for line in finished.stdout.splitlines():
                words = line.split(" ")
                if words[0] == "TIME" and round_number > 0:
                    times.setdefault(words[1], {}).setdefault(job, []).append(float(words[2]))
                elif words[0] == "CHECK":
                    results.setdefault(words[1], set()).add(words[2])
                elif words[0] == "ALIAS":
                    results.setdefault("alias", set()).add(words[1])
    print("metric (ns)".ljust(16) + "".join(job.rjust(14) for job in jobs))
    for metric, by_job in times.items():
        print(metric.ljust(16) + "".join(f"{statistics.median(by_job[job]):14.1f}" for job in jobs))
    report_agreement(results)


def run_memory(exes: dict[str, str]) -> None:
    """Prints the peak working set of each case of mem_main.ar and checks that the results agree.

    exes: label -> path of the exe. Example: run_memory({"base": "a.exe", "cur": "b.exe"})
    """
    get_memory = ctypes.windll.kernel32.K32GetProcessMemoryInfo
    get_memory.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
    folders = prepare(exes, "mem_core.ar", "mem_main.ar")
    results: dict[str, set[str]] = {}
    print("peak (MB)".ljust(16) + "".join(f"{label}/{mode}".rjust(14) for label, mode in folders))
    cases = (("appended", (10, 20, 47, 100, 300, 1000)), ("joined", (10, 47, 100, 300, 1000)), ("prefix", (200, 1000)))
    for kind, sizes in cases:
        for size in sizes:
            case_name = f"{kind}_{size}"
            peaks_mb: list[float] = []
            for (label, _), folder in folders.items():
                case_env = dict(os.environ, MEM_KIND=kind, MEM_SIZE=str(size))
                process = subprocess.Popen([exes[label], "mem_main.ar"], cwd=folder, env=case_env, text=True,
                                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
                try:
                    output, _ = process.communicate(timeout=TIMEOUT_SEC)
                except subprocess.TimeoutExpired:
                    process.kill()
                    sys.exit(f"ABNORMAL TERMINATION: {label} {case_name} exceeded {TIMEOUT_SEC} s (killed)")
                if process.returncode != 0:
                    sys.exit(f"FAILED {label} {case_name}\n{output[-800:]}")
                results.setdefault(case_name, set()).add(output.strip())
                counters = MemoryCounters(size=ctypes.sizeof(MemoryCounters))
                if not get_memory(int(process._handle), ctypes.byref(counters), counters.size):
                    sys.exit("K32GetProcessMemoryInfo failed")
                peaks_mb.append(counters.peak_working_set / 2**20)
            print(case_name.ljust(16) + "".join(f"{peak:14.1f}" for peak in peaks_mb))
    report_agreement(results)


def report_agreement(results: dict[str, set[str]]) -> None:
    """Stops with exit code 1 if a name has more than one result. Example: report_agreement({"char_10": {"1.0"}})"""
    different = {name: found for name, found in results.items() if len(found) != 1}
    if different or not results:
        sys.exit(f"CHECK: results differ or are missing: {different}")
    print("CHECK: all runs agree")


def main(args: list[str]) -> None:
    """Runs the command line `args` (see the top of the file). Example: main(["time", "5", "cur=arrow.exe"])"""
    if len(args) >= 3 and args[0] == "time":
        run_time(int(args[1]), dict(item.split("=", 1) for item in args[2:]))
    elif len(args) >= 2 and args[0] == "memory":
        run_memory(dict(item.split("=", 1) for item in args[1:]))
    else:
        sys.exit(__doc__)


main(sys.argv[1:])
