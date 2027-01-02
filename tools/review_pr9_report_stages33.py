"""Summarize the paired stage measurements in the three downloaded archives."""
import json
import math
from pathlib import Path
import statistics
import sys
import zipfile


def review(folder):
    hosts = []
    for host in range(3):
        with zipfile.ZipFile(folder/f'pr9-reports-stages-{host}.zip') as z:
            rows = [json.loads(s) for s in z.read('stages.jsonl').splitlines()]
            assert json.loads(z.read('builds.json'))['hashes'] == {
                'W':'3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6',
                '3':'15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9'}
        assert len(rows) == 72 and all(r['host']==host and r['results']==[[6000,1000,2000,600]] for r in rows)
        table = {(r['stage'],r['block'],r['build']):r['ms']['script'] for r in rows}
        assert len(table)==72
        hosts.append(table)
    for stage in ('original','parse','read','validate','add','consume'):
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


if __name__ == '__main__':
    review(Path(sys.argv[1]))
