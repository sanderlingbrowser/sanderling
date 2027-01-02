"""Puts the English dictionaries of SCOWL into one small file.

    python make.py FOLDER

FOLDER has the unpacked `hunspell-en_*.zip` files of https://sourceforge.net/projects/wordlist/files/speller/,
each in a folder of its own: en_US, en_GB-ise, en_GB-ize, en_CA and en_AU. Most words are in all of
them, so each is written once, below a line with the dictionaries that have it.
"""

import gzip
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
# Both "organise" and "organize" are right in Britain.
DICTIONARIES = {"U": ["en_US"], "G": ["en_GB-ise", "en_GB-ize"], "C": ["en_CA"], "A": ["en_AU"]}


def lines(path):
    return path.read_text(encoding="utf-8").splitlines()


def main(folder):
    who = {}
    rules = set()
    for letter, names in DICTIONARIES.items():
        for name in names:
            # The first line is the number of words.
            for entry in lines(folder / name / f"{name}.dic")[1:]:
                if entry and letter not in who.setdefault(entry, ""):
                    who[entry] += letter
            rules.add("\n".join(line for line in lines(folder / name / f"{name}.aff") if line[:1] != "#"))
    # One text is enough for all only if they are the same.
    (rules,) = rules
    (HERE / "english.aff").write_text(rules.strip() + "\n", encoding="utf-8", newline="\n")
    groups = {}
    for entry, letters in who.items():
        groups.setdefault(letters, []).append(entry)
    text = "".join(f"={letters}\n" + "".join(f"{entry}\n" for entry in sorted(groups[letters])) for letters in sorted(groups))
    (HERE / "english.dic.gz").write_bytes(gzip.compress(text.encode(), 9, mtime=0))


main(Path(sys.argv[1]))
