"""Isolate parsing, validation and accumulation from the repository's report page."""
from http.server import HTTPServer
from pathlib import Path
import hashlib
import json
import math
import os
import statistics
import sys
import threading

import bench_engine
from bench_jit import Page
from bench_release_variants import stage_binaries


def pages():
    original, _, expected = bench_engine.workload('reports')
    assert hashlib.sha256(original).hexdigest() == 'f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb'
    prefix, marker, _ = bench_engine.CASES['metrics'].partition('const totals=emptyDay();')
    assert marker and prefix.count('report = JSON.parse(text);') == 1
    probe = '''const totals=[0,0,0,0];
for (let i=0; i<6000; i++) {
    const report=VALUE;
    totals[0]+=report.daily;
    totals[1]+=report.monthly;
    totals[2]+=report.platform==='linux';
    totals[3]+=report.version==='0.1.0-preview.7';
}
return totals;'''
    add = '''const totals=emptyDay();
for(let i=0;i<6000;i++) add(totals,rows[i%120]);
return [totals.daily,totals.monthly,totals.platforms.linux,totals.versions['0.1.0-preview.7']];'''
    parsed = '\nconst rows=inputs.map(text=>JSON.parse(text));\n'
    cases = {
        'consume': (prefix+parsed,probe.replace('VALUE','rows[i%120]')),
        'parse': (prefix,probe.replace('VALUE','JSON.parse(inputs[i%120])')),
        'read': (prefix,probe.replace('VALUE','read(inputs[i%120])')),
        'validate': (prefix.replace('report = JSON.parse(text);','report = text;')+parsed,
                     probe.replace('VALUE','read(rows[i%120])')),
        'add': (prefix+parsed,add),
    }
    results = {'original': original}
    for name, (setup, body) in cases.items():
        program = ("<!doctype html><script>" + setup + "\nconst t=performance.now();const value=(function(){\n"
                   + body + "\n})();document.title=JSON.stringify([[performance.now()-t,value]]);</script>")
        results[name] = program.encode()
    return results, expected


def predicate_pages():
    stages, expected = pages()
    control = stages['validate']
    checks = {
        'keys': b'Object.keys(report).length === KEYS.length',
        'flags': b'FLAGS.every((flag) => typeof report[flag] === "boolean")',
        'platform': b'SYSTEMS.includes(report.platform)',
        'version': b'VERSION.test(report.version)',
    }
    fixtures = {'original': stages['original'], 'validate': control}
    for name, check in checks.items():
        assert control.count(check) == 1
        # These pages contain only the benchmark's known-valid rows. The production
        # validator and the unmodified page control still exercise all predicates.
        fixtures['skip_' + name] = control.replace(check, b'true')
    return fixtures, expected


def main(host):
    if os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise RuntimeError('Use the hosted Linux runner.')
    out = Path('results')
    out.mkdir()
    spec = json.loads(Path('base/tools/linux-pr9-merge33.json').read_text())
    spec['builds'] = {key:spec['builds'][key] for key in ('W','3')}
    apps = {key:Path('engines')/key/'sanderling' for key in spec['builds']}
    stage_binaries(spec, apps)
    fixtures, expected = predicate_pages() if os.environ.get('PREDICATE_STUDY') else pages()
    (out/'fixtures.json').write_text(json.dumps({k:hashlib.sha256(v).hexdigest() for k,v in fixtures.items()}))
    names = list(fixtures)
    ratios = {name:[] for name in names}
    with HTTPServer(('127.0.0.1',0),Page) as server, (out/'stages.jsonl').open('w') as raw:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        url = f'http://127.0.0.1:{server.server_port}/suite'
        for block in range(6):
            rotate = (block+host) % len(names)
            order=names[rotate:]+names[:rotate]
            for offset,name in enumerate(order):
                server.pages={'/suite':fixtures[name]}
                pair={}
                for key in (('W','3') if (block+host+names.index(name))%2 else ('3','W')):
                    result=bench_engine.run(apps[key],url,{},False,['script'])
                    if result['results'] != expected:
                        raise ValueError((key,name,result))
                    pair[key]=result['ms']['script']
                    raw.write(json.dumps(dict(host=host,block=block,position=offset,stage=name,build=key,**result))+'\n')
                    raw.flush()
                ratios[name].append(math.log(pair['3']/pair['W']))
        server.shutdown()
    print({name:round(100*math.expm1(statistics.median(r)),2) for name,r in ratios.items()})


if __name__ == '__main__':
    main(int(sys.argv[1]))
