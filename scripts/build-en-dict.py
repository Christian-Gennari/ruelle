#!/usr/bin/env python3
"""Build an offline Ruelle dictionary SQLite file for USB sideloading.

The output is a read-only database that `ruelle-shell` opens locally with
`OpenFlags::SQLITE_OPEN_READ_ONLY`; no Wi-Fi or network is ever used on the
Kobo. Copy the built file to:

    /mnt/onboard/dictionaries/en.dict.sqlite

(or `/mnt/onboard/.adds/ruelle/dictionaries/en.dict.sqlite`), then eject.

Supported input formats
-----------------------
1. TSV (`--format tsv`, or a `.tsv`/`.txt` file):

       word<TAB>pos<TAB>definition
       # comments and blank lines are ignored

   Definitions such as WordNet / GCIDE exports are easy to convert to this
   three-column form.

2. JSONL (`--format jsonl` or `--format kaikki`, `.jsonl` files):

   - Kaikki/Wiktionary JSONL: each object has `word`, `pos`, and
     `senses[].glosses[0]`.
   - Simple JSONL: each object has `word`, `pos`, and `definition`.

3. Open English WordNet (`--format oewn`, or a `.zip` file): the JSON release
   from https://github.com/globalwordnet/english-wordnet/releases. Irregular
   forms (`smote` -> `smite`) go into the `forms` table.

`scripts/build-dictionary.sh` builds the dictionary that ships with Ruelle.

Example (open English data, converted to TSV before building)
-------------------------------------------------------------
    python3 scripts/build-en-dict.py \\
        --input wordnet-en.tsv \\
        --output en.dict.sqlite \\
        --name "English Dictionary (WordNet 3.0)" \\
        --license "WordNet 3.0"

The script normalizes words to lower-case lookup form (stripping surrounding
punctuation and trailing possessives) and writes:

    meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)
    entries(id INTEGER PRIMARY KEY, word TEXT NOT NULL, pos TEXT NOT NULL,
            sense_order INTEGER NOT NULL, definition TEXT NOT NULL)
    INDEX idx_entries_word ON entries(word)

License of the source dictionary data is recorded in `meta.license`; respect
that license when redistributing the generated SQLite file.
"""

from __future__ import annotations

import argparse
import json
import os
import sqlite3
import sys
import zipfile
from pathlib import Path

PUNCTUATION = " \t\n\r.,;:!?\"'“”‘’()[]{}<>«»—–-…_*/\\|~`^="


def normalize_word(raw: str) -> str | None:
    word = raw.strip()
    if not word:
        return None
    while True:
        before = word
        word = word.strip(PUNCTUATION)
        if not word:
            return None
        if word.endswith("'s") or word.endswith("’s"):
            word = word[:-2]
        elif word.endswith("'") or word.endswith("’"):
            word = word[:-1]
        if word == before:
            break
        if not word:
            return None
    word = word.strip(PUNCTUATION).lower().replace("’", "'").strip()
    if not word or not any(ch.isalnum() for ch in word):
        return None
    return word


def read_tsv(path: Path):
    with path.open("r", encoding="utf-8-sig", errors="replace") as fh:
        for line_no, raw in enumerate(fh, 1):
            line = raw.rstrip("\r\n")
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = line.split("\t", 2)
            if len(parts) < 3:
                # Some apparently simple inputs separate with a single
                # character we do not guess at: report the malformed line.
                print(
                    f"warning: {path}:{line_no}: expected word<TAB>pos<TAB>definition, skipped",
                    file=sys.stderr,
                )
                continue
            word_raw, pos_raw, definition = (p.strip() for p in parts)
            if line_no == 1 and word_raw.lower() == "word" and pos_raw.lower() == "pos":
                continue
            word = normalize_word(word_raw)
            if not word or not definition:
                continue
            pos = pos_raw.lower() or "unknown"
            yield word, pos, definition


def read_jsonl(path: Path):
    with path.open("r", encoding="utf-8-sig", errors="replace") as fh:
        for line_no, raw in enumerate(fh, 1):
            line = raw.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError as err:
                print(f"warning: {path}:{line_no}: invalid JSON ({err}), skipped", file=sys.stderr)
                continue
            if not isinstance(obj, dict):
                continue
            word = normalize_word(str(obj.get("word", "")))
            if not word:
                continue
            pos = str(obj.get("pos", "unknown")).strip().lower() or "unknown"
            if isinstance(obj.get("senses"), list):
                for sense in obj["senses"]:
                    if not isinstance(sense, dict):
                        continue
                    glosses = sense.get("glosses")
                    gloss = ""
                    if isinstance(glosses, list) and glosses:
                        gloss = str(glosses[0]).strip()
                    elif isinstance(sense.get("gloss"), str):
                        gloss = sense["gloss"].strip()
                    if gloss:
                        yield word, pos, gloss
            else:
                definition = str(obj.get("definition", "")).strip()
                if definition:
                    yield word, pos, definition


WORDNET_POS = {"n": "noun", "v": "verb", "a": "adjective", "s": "adjective", "r": "adverb"}


def read_oewn(path: Path):
    """Entries and irregular forms of an Open English WordNet JSON release.

    Returns `(entries, forms)`: `(word, pos, definition)` rows, and
    `(form, word)` rows.
    """
    lemmas: dict[str, dict] = {}
    definitions: dict[str, str] = {}
    with zipfile.ZipFile(path) as archive:
        for name in sorted(archive.namelist()):
            base = name.rsplit("/", 1)[-1]
            if not base.endswith(".json") or base == "frames.json":
                continue
            data = json.loads(archive.read(name))
            if base.startswith("entries-"):
                lemmas.update(data)
            else:
                for synset, body in data.items():
                    definitions[synset] = body["definition"][0].strip()

    entries = []
    forms = set()
    # Lower-case words come before names, so `may` starts with the verb and
    # not with the month.
    for lemma in sorted(lemmas, key=lambda w: (w.lower(), w != w.lower(), w)):
        word = normalize_word(lemma)
        if not word:
            continue
        by_pos: dict[str, list[str]] = {}
        for key, body in lemmas[lemma].items():
            # Homographs have keys such as `n-1` and `n-2`.
            pos = WORDNET_POS[key[0]]
            senses = by_pos.setdefault(pos, [])
            for sense in body["sense"]:
                definition = definitions[sense["synset"]]
                if definition not in senses:
                    senses.append(definition)
            for raw in body.get("form", []):
                form = normalize_word(raw)
                if form and form != word:
                    forms.add((form, word))
        # The word class with the most senses is nearly always the main one.
        for pos, senses in sorted(by_pos.items(), key=lambda kv: -len(kv[1])):
            entries.extend((word, pos, definition) for definition in senses)
    return entries, sorted(forms)


def detect_format(path: Path, forced: str | None) -> str:
    if forced:
        return forced
    if path.suffix.lower() in {".tsv", ".txt"}:
        return "tsv"
    if path.suffix.lower() == ".zip":
        return "oewn"
    return "jsonl"


def build(args: argparse.Namespace) -> int:
    output = Path(args.output)
    if output.exists():
        output.unlink()
    for suffix in ("-wal", "-shm", "-journal"):
        sidecar = Path(f"{output}{suffix}")
        if sidecar.exists():
            sidecar.unlink()

    inputs = [Path(p) for p in args.input]
    for path in inputs:
        if not path.is_file():
            print(f"error: input file not found: {path}", file=sys.stderr)
            return 2

    if output.parent and not output.parent.exists():
        output.parent.mkdir(parents=True, exist_ok=True)

    conn = sqlite3.connect(str(output))
    conn.executescript(
        """
        PRAGMA journal_mode = DELETE;
        PRAGMA synchronous = FULL;
        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE entries (
            id INTEGER PRIMARY KEY,
            word TEXT NOT NULL,
            pos TEXT NOT NULL,
            sense_order INTEGER NOT NULL,
            definition TEXT NOT NULL
        );
        CREATE INDEX idx_entries_word ON entries(word);
        CREATE TABLE forms (
            form TEXT NOT NULL,
            word TEXT NOT NULL,
            PRIMARY KEY (form, word)
        ) WITHOUT ROWID;
        """
    )

    entry_count = 0
    orders: dict[tuple[str, str], int] = {}
    with conn:
        insert = conn.cursor()
        for path in inputs:
            fmt = detect_format(path, args.format)
            if fmt == "oewn":
                reader, forms = read_oewn(path)
                insert.executemany("INSERT OR IGNORE INTO forms(form, word) VALUES (?, ?)", forms)
            else:
                reader = read_tsv(path) if fmt == "tsv" else read_jsonl(path)
            for word, pos, definition in reader:
                key = (word, pos)
                order = orders.get(key, 0)
                orders[key] = order + 1
                insert.execute(
                    "INSERT INTO entries(word, pos, sense_order, definition) VALUES (?, ?, ?, ?)",
                    (word, pos, order, definition),
                )
                entry_count += 1
        meta = [
            ("format_version", "1"),
            ("language", args.language.strip().lower()),
            ("name", args.name.strip()),
            ("license", args.license.strip()),
            ("entry_count", str(entry_count)),
        ]
        insert.executemany("INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)", meta)
    conn.execute("VACUUM")
    conn.close()

    print(
        f"wrote {output} ({entry_count} senses, language={args.language.lower()}, "
        f"license={args.license})"
    )
    print(f"copy it over USB to /mnt/onboard/dictionaries/{output.name}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Build en.dict.sqlite for Ruelle OS offline definitions."
    )
    parser.add_argument(
        "--input",
        action="append",
        required=True,
        help="input TSV or JSONL file (repeatable)",
    )
    parser.add_argument(
        "--output",
        default="en.dict.sqlite",
        help="output SQLite path (default: ./en.dict.sqlite)",
    )
    parser.add_argument("--format", choices=["tsv", "jsonl", "kaikki", "oewn"], default=None)
    parser.add_argument("--language", default="en")
    parser.add_argument("--name", default="English Dictionary")
    parser.add_argument("--license", default="CC-BY-SA-4.0")
    args = parser.parse_args()
    if args.format == "kaikki":
        args.format = "jsonl"
    return build(args)


if __name__ == "__main__":
    raise SystemExit(main())
