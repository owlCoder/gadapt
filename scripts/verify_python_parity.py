#!/usr/bin/env python3
"""Proveri zamrznutu Python referencu i Rust paritet bez promene radnih grana."""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]


class VerificationError(Exception):
    pass


def command_output(command: list[str]) -> str:
    return subprocess.check_output(command, cwd=ROOT, text=True, stderr=subprocess.STDOUT).strip()


def export_reference(commit: str, destination: Path) -> None:
    archive = subprocess.check_output(
        ["git", "archive", "--format=tar", commit, "gadapt", "tests", "setup.py"], cwd=ROOT
    )
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as entries:
        for member in entries:
            relative = PurePosixPath(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise VerificationError("Nedozvoljena putanja u referentnoj arhivi")
            target = destination.joinpath(*relative.parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                target.parent.mkdir(parents=True, exist_ok=True)
                content = entries.extractfile(member)
                if content is None:
                    raise VerificationError("Nedostaje sadržaj referentne datoteke")
                with target.open("xb") as output:
                    shutil.copyfileobj(content, output)
            else:
                raise VerificationError("Referentna arhiva sme sadržati samo obične datoteke i direktorijume")


def verify(args: argparse.Namespace, report: dict) -> None:
    pin = json.loads((ROOT / "parity/python-reference.json").read_text(encoding="utf-8"))
    commit = pin["commit"]
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise VerificationError("Python referenca mora biti pun Git SHA-1")
    report["reference"] = pin
    available = subprocess.run(
        ["git", "cat-file", "-e", commit + "^{commit}"], cwd=ROOT, capture_output=True
    ).returncode == 0
    if not available:
        if not args.fetch_reference:
            raise VerificationError("Nedostaje zamrznuta referenca; ponovi sa --fetch-reference")
        subprocess.run(["git", "fetch", "--no-tags", "--depth=1", args.reference_remote, commit], cwd=ROOT, check=True)
    interpreter = shutil.which(args.python)
    if interpreter is None:
        raise VerificationError("Nije pronađen zadati Python interpreter")
    runtime = json.loads(command_output([
        interpreter, "-c",
        "import json,sys,numpy; print(json.dumps({'python':sys.version,'numpy':numpy.__version__}))",
    ]))
    expected_numpy = args.numpy_version or pin["numpy"]
    report.update(runtime=runtime, expected_numpy=expected_numpy)
    if runtime["numpy"] != expected_numpy:
        raise VerificationError(f"Očekivan NumPy {expected_numpy}, pronađen {runtime['numpy']}")
    report.update(
        platform=platform.platform(),
        rustc=command_output(["rustc", "--version", "--verbose"]),
        rust_commit=command_output(["git", "rev-parse", "HEAD"]),
        working_tree_dirty=bool(command_output(["git", "status", "--porcelain"])),
    )
    paths = [ROOT / "Cargo.toml", ROOT / "Cargo.lock", ROOT / "parity/python-reference.json"]
    paths += [p for folder in ["src", "tests", "scripts"] for p in (ROOT / folder).rglob("*") if p.is_file() and p.suffix in {".py", ".rs"}]
    report["source_sha256"] = {
        p.relative_to(ROOT).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(paths)
    }
    with tempfile.TemporaryDirectory(prefix="gadapt-python-parity-") as temporary:
        source = Path(temporary)
        export_reference(commit, source)
        environment = dict(os.environ, PYTHONPATH=str(source), PYTHONDONTWRITEBYTECODE="1", PYTHONNOUSERSITE="1", PYTHONHASHSEED="0")
        environment.update(GADAPT_PYTHON=interpreter, GADAPT_PYTHON_SOURCE=str(source))
        steps = [
            ("Python regresije", [interpreter, "-m", "unittest", "discover", "-s", "tests", "-q"], source),
            ("Rust i Python paritet", ["cargo", "test", "--locked", "--test", "python_parity", "--", "--ignored"], ROOT),
        ]
        for label, command, cwd in steps:
            print(f"Provera: {label}", flush=True)
            start = time.monotonic()
            result = subprocess.run(command, cwd=cwd, env=environment, capture_output=True, text=True, errors="replace")
            entry = {
                "label": label, "command": command, "returncode": result.returncode,
                "elapsed_seconds": time.monotonic() - start,
                "stdout": result.stdout, "stderr": result.stderr,
            }
            report["steps"].append(entry)
            if result.returncode:
                print(result.stdout + result.stderr, file=sys.stderr)
                raise VerificationError(f"Provera nije prošla: {label}")
            if label == "Python regresije":
                match = re.search(r"Ran (\d+) tests?", result.stdout + result.stderr)
                if match is None or int(match[1]) != pin["unittest_count"]:
                    raise VerificationError("Broj Python testova ne odgovara zamrznutoj referenci")
                report["python_unittest_count"] = int(match[1])
            print(f"Prošlo: {label}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", default=sys.executable, help="Python sa NumPy paketom")
    parser.add_argument("--numpy-version", help="Eksplicitna alternativna NumPy verzija za proveru kompatibilnosti")
    parser.add_argument("--fetch-reference", action="store_true", help="Preuzmi nedostajući referentni commit")
    parser.add_argument("--reference-remote", default="origin", help="Git remote ili URL sa referentnim commit-om (podrazumevano origin)")
    parser.add_argument("--report", type=Path, help="Nova JSON datoteka sa poreklom i punim izlazima provera")
    args = parser.parse_args()
    if args.report is not None and args.report.exists():
        parser.error("Izveštaj već postoji; izaberi novu putanju da se prethodni dokaz ne prepiše")
    report: dict = {"schema_version": 1, "status": "failed", "steps": []}
    code = 1
    try:
        verify(args, report)
        report["status"] = "passed"
        code = 0
    except (VerificationError, subprocess.SubprocessError, OSError, ValueError, KeyError, tarfile.TarError) as error:
        report["error"] = str(error)
        print(f"Greška: {error}", file=sys.stderr)
    finally:
        if args.report is not None:
            args.report.parent.mkdir(parents=True, exist_ok=True)
            with args.report.open("x", encoding="utf-8") as output:
                json.dump(report, output, ensure_ascii=False, indent=2)
                output.write("\n")
            print(f"Izveštaj: {args.report}")
    return code


if __name__ == "__main__":
    raise SystemExit(main())
