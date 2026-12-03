"""Full-page validation for the correctness-only same-ancestor and merge overlap runs."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

from aenvbench import guest

def enable():
    build_original=guest.build

    def build(directory):
        built=build_original(directory)
        directory=Path(directory)
        source=(guest.HERE/"workset.c").read_text()
        start=source.index("static int page_ok(size_t p) {")
        end=source.index("\n}", start)
        source=source[:start]+"""static int page_ok(size_t p) {
    for (size_t w = 0; w < WORDS; w++) {
        if (mem[p * WORDS + w] != word(p, ver[p], w)) return 0;
    }
    return 1;"""+source[end:]
        old="""        uint64_t digest = 0;
        for (size_t p = 0; p < pages; p++)
            digest = hash(digest ^ mem[p * WORDS] ^ hash(p));"""
        new="""        uint64_t digest = 14695981039346656037ull;
        for (size_t i = 0; i < pages * WORDS; i++)
            digest = (digest ^ mem[i]) * 1099511628211ull;"""
        if source.count(old)!=1:
            raise ValueError("unexpected reference workset fingerprint implementation")
        source=source.replace(old,new)
        target=directory/"full-workset"
        copy=directory/"full-workset.c"
        copy.write_text(source)
        subprocess.run(["gcc","-O2","-Wall","-Wextra","-Werror","-static","-o",str(target),str(copy)],check=True)
        out=Path(sys.argv[sys.argv.index("--out")+1])
        identity={"check_words_per_page":512,"fingerprint_words_per_page":512,
                  "upstream_sha256":sha256((guest.HERE/"workset.c").read_bytes()).hexdigest(),
                  "source_sha256":sha256(source.encode()).hexdigest(),"binary_sha256":sha256(target.read_bytes()).hexdigest()}
        (out/"workset-identity.json").write_text(json.dumps(identity,indent=2))
        return {**built,"workset":target}

    guest.build=build
