"""Summarize the paired stage measurements in the three downloaded archives."""
import json
import math
from pathlib import Path
import statistics
import sys
import zipfile


def review(folder, name='stages'):
    stages = {
        'predicates': ('original','validate','skip_keys','skip_flags','skip_platform','skip_version'),
        'flags': ('original','inline','captured','loop','unrolled','named'),
        'batches': ('original','repeated','distinct-spelling','varied-versions'),
        'stages': ('original','parse','read','validate','add','consume'),
    }[name]
    hosts = []
    fixtures = None
    for host in range(3):
        with zipfile.ZipFile(folder/f'pr9-reports-{name}-{host}.zip') as z:
            actual = json.loads(z.read('fixtures.json'))
            assert set(actual) == set(stages) and actual['original'] == 'f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb'
            assert fixtures is None or fixtures == actual
            fixtures = actual
            rows = [json.loads(s) for s in z.read('stages.jsonl').splitlines()]
            assert json.loads(z.read('builds.json'))['hashes'] == {
                'W':'3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6',
                '3':'15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9'}
        required = 6 * 2 * len(stages)
        assert len(rows) == required and all(r['host']==host and r['results']==[[6000,1000,2000,600]] for r in rows)
        table = {(r['stage'],r['block'],r['build']):r['ms']['script'] for r in rows}
        assert len(table)==required
        hosts.append(table)
    for stage in stages:
        estimates = []
        times = []
        for table in hosts:
            before = [table[stage,b,'W'] for b in range(6)]
            after = [table[stage,b,'3'] for b in range(6)]
            estimates.append(statistics.median(math.log(a/b) for a,b in zip(after,before)))
            times.append((statistics.median(before),statistics.median(after)))
        mean = statistics.mean(estimates)
        half = 4.30265 * statistics.stdev(estimates)/math.sqrt(3)
        pct = [round(100*math.expm1(v),2) for v in (mean,mean-half,mean+half)]
        print(stage, 'W/33 ms', [[round(v,2) for v in t] for t in times], '33 vs W with 95% interval', pct)

        control = {'predicates':'validate','flags':'inline'}.get(name)
        if control is not None and stage not in ('original', control):
            savings = {}
            for key in ('W','3'):
                savings[key] = [statistics.median(t[control,b,key] - t[stage,b,key]
                                                  for b in range(6)) for t in hosts]
            print('paired median time saved versus control, ms',
                  {k:[round(n, 2) for n in v] for k, v in savings.items()})


if __name__ == '__main__':
    review(Path(sys.argv[1]), sys.argv[2].lstrip('-') if len(sys.argv)>2 else 'stages')
