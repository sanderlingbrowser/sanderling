"""Trains the small model that the welcome page (src/welcome/) uses to understand what somebody
writes about how they use the web. Needs numpy. Writes src/welcome/model.js.

    python3 tools/welcome/train.py

The sentences it learns from are made here from parts. Those it is checked with, in check*.txt, were written apart from them: never copy one into the parts, or the numbers mean nothing.
"""

import base64
import itertools
import json
import random
import re
from pathlib import Path

import numpy

HERE = Path(__file__).parent
OUT = HERE.parent.parent / "src/welcome/model.js"
SIZE = 1 << 13
SEED = 7
# From here on a wish counts. Guessing wrong costs more than missing something.
SURE = 0.5

# What a wish is about. Each is a list of clauses; {a|b} is one of these.
SAYS = {
    "dark": """
        {bright|white|light} {colors|pages|screens|themes|light} {give|gives} me {headaches|migraines}
        {the glare|glare|the brightness|all that white|so much white} {hurts|bothers me|is too much|is tiring|gets to me}
        {evening|nighttime|night|late} {browsing|reading|use}
        i'm up {late|all night}
        i {like|love|prefer|want} {dark mode|it dark|dark colors|a dark theme|black backgrounds|night mode}
        {bright|white} {screens|pages|windows|backgrounds} {hurt|burn|blind} {me|my eyes}
        i {browse|read|work|am online|use it} {mostly |}{at night|late at night|in bed|after midnight|in the dark|in the evening}
        {not too|nothing too} bright
        i {hate|don't like|can't stand} {bright|white|light} {screens|backgrounds|pages|mode|themes}
        {dark mode|dark theme|night owl|dark everything|make it dark|keep it dark}
        i'm a night owl
        i {work|have} night shifts
        light mode {is awful|gives me headaches|hurts}
        easy on the eyes at night""",
    "light": """
        i {like|love|prefer|want} {light mode|it bright|it light|bright colors|a light theme|white backgrounds}
        i {hate|don't like|can't read|can't stand} {dark mode|dark themes|dark screens|black backgrounds|white text on black}
        {light mode|light theme|keep it bright|make it bright and light}
        i {sit|work} {outside|in the sun|by a bright window}
        {no|never} dark mode
        not dark""",
    "large": """
        my {eyes|eyesight|vision} {isn't|aren't} {great|good|the best|sharp|getting better}
        {text|letters|fonts|buttons} {should|have to|must} be {big|bigger|large|readable}
        i'm {not young anymore|sixty|65|68|72|78|83|in my seventies|in my eighties|an old man|an old woman|a senior}
        {seniors|old people|older people} should be able to read it
        {poor|bad|low|weak} {vision|eyesight|eyes}
        {the |}{text|letters|writing|print|font|words|everything|things} {is|are} {always |usually |often |}{too small|tiny|hard to read|hard to see}
        i {need|want|like|prefer} {bigger|larger|big|large} {text|letters|fonts|print|writing|buttons}
        i {can't|don't|can hardly|cannot} {see|read} {very well|small text|so well|well|tiny letters|small print}
        my {eyes|eyesight|vision} {is|are} {bad|poor|weak|not what they were|getting worse|getting old|not great}
        my eyes {get|are} {tired|strained|sore}
        i {forget|always lose|need} my {reading |}glasses
        {make everything bigger|bigger text please|large print|big letters}
        i {squint|have to lean in|zoom in} {a lot|all the time|on every page|to read}
        i'm {seventy|eighty|almost blind|visually impaired|farsighted|older now}
        it's for my {grandma|grandmother|grandfather|elderly mother|old dad|grandpa}""",
    "tabs": """
        {twenty|thirty|sixty|200|70|30} {tabs|pages} {open|at once|in one window}
        i {open|have} {every link|everything} in a new tab
        {can never find|always lose} the tab i {need|want|had}
        i {have|keep|open|end up with|live in|always have} {lots of|a lot of|so many|too many|a hundred|hundreds of|dozens of|50|fifty|a million|a ton of|way too many|100|like 40} {open |}tabs{ open|}
        {tab|tabs} {hoarder|addict|everywhere|chaos|overload}
        i never close {tabs|my tabs|anything|a tab}
        i {lose|can't find|lose track of} {my tabs|the right tab|which tab is which|tabs}
        my tabs {get|are} {tiny|so small i can't read them|out of control|a mess}
        i {like|want|prefer} {tabs on the side|vertical tabs|my tabs in a list|side tabs|a tab list}
        i {research|compare|juggle} {many|lots of|ten} {things|sites|projects|pages} {at once|at the same time|in parallel}
        i jump between {lots of|many|so many} {sites|pages|things}""",
    "private": """
        i {care about|value|want|need|worry about|like} {my |more |}{privacy|private browsing|anonymity|data protection}
        i {don't want|hate|am sick of|am tired of|don't like} {being tracked|to be tracked|being followed|being watched|trackers|tracking|companies spying on me|to be spied on|ads following me|being profiled|my data sold}
        {nobody|no one} {should|needs to|has to} {know|see} what i {do|read|look at|search|visit}
        {keep|leave} {my data|me|my stuff|everything} {private|alone|to myself|on my computer|secret}
        i don't trust {google|big tech|facebook|advertisers|companies|websites|anyone}
        {don't|do not|never} {track|spy on|follow|share|sell|collect} {me|my data|anything about me|anything}
        {no|zero|without} {tracking|spying|telemetry|data collection|surveillance}
        {privacy first|privacy matters|as private as possible|maximum privacy|leave no trace}
        i share this computer {and don't want others to see|with others|with my family}
        i'm a {journalist|lawyer|activist} {and need to protect my sources|with confidential work|}""",
    "quiet": """
        {windows|things|messages|boxes} {popping up|jumping out at me|everywhere}
        i don't want to be {asked|bothered|disturbed|interrupted|nagged} {all the time|by sites|constantly|}
        {no|fewer|stop|without|turn off|i hate|i don't want|block} {pop-ups|popups|notifications|interruptions|nagging|annoying questions|alerts|pings|cookie banners and alerts}
        {sites|websites|pages} {keep|always} {asking|begging|nagging} {me |}{to send notifications|for permission|questions}
        i {want|need|like} {peace and quiet|peace|calm|it calm|quiet|things quiet|no noise}
        {leave me alone|don't bother me|don't interrupt me|no nonsense|stay out of my way|get out of my way}
        {calm|quiet|peaceful|nothing that blinks|nothing flashing|no clutter}
        i get {stressed|overwhelmed|annoyed|anxious} {by|with} {all the noise|so many things on the screen|interruptions|busy pages}
        everything {online|on the web} is so {loud|noisy|busy|pushy}""",
    "resume": """
        {pick up|continue|start|carry on} where i {left off|stopped|was}
        {keep|remember|restore|bring back|reopen|save} {my tabs|what i had open|my pages|my session|everything that was open}
        i {never want to|hate to|always} {lose|losing} {my place|what i had open|my open pages|my work when it closes}
        {open|start} with {what i had|the same pages|yesterday's pages|my last tabs}
        i {work on the same|come back to the same} {things|pages|projects} {every day|for days|for weeks}
        my {projects|research} {take|takes} {days|weeks|months}""",
    "lean": """
        my {computer|laptop|pc|machine|macbook} is {old|slow|ancient|weak|cheap|from 2015|ten years old|always out of memory|a potato}
        i {have|only have|got} {an old|a slow|a cheap|a weak|4 gb|8 gb|little|not much} {computer|laptop|pc|of ram|ram|memory|of memory}
        {chrome|my browser|it} {eats|uses|takes|hogs} {all my|so much|too much} {ram|memory|battery}
        my {fan|fans|laptop} {is|are|gets|get} {loud|always on|so hot|hot}
        {everything|my computer|it} {freezes|lags|slows down|crawls|hangs}{ when i browse|}
        {use less memory|save battery|save memory|go easy on my battery|lightweight}
        my battery {dies|drains|is empty} {too fast|quickly|after an hour}
        i {edit videos|play games|run big programs} {while i browse|at the same time}""",
    "mail": """
        i {live in|spend all day in|mostly use|am always in|check} {gmail|my gmail|google mail}
        {gmail|google mail} {all day|is my office|is always open|first thing in the morning|takes forever to load|is slow}
        i mostly {do|check|answer|write|read} {email|emails|mail} in gmail""",
    "reading": """
        i {read|mostly read|love reading|like to read|love to read} {a lot|the news|articles|long articles|blogs|essays|stories|novels|fan fiction|books online|newspapers|papers|long texts|all day|substack}
        i'm {a reader|a bookworm|always reading|a big reader}
        {reading|news|articles|long reads} {mostly|mainly|is what i do|every morning}
        {news and blogs|just the news|the morning paper|i use it for the news}
        {it would be nice|i want} to {just read|read without clutter|read like a book}""",
    "focus": """
        {studying|cramming|preparing|learning|revising} for {exams|a test|finals|my degree|school|a certificate}
        i keep {ending up|landing|getting lost|wandering off} {on youtube|on social media|on reddit|somewhere else}
        {writing a book|writing a paper|deep work|i need to finish something|i'm on a deadline}
        {school work|schoolwork|homework|coursework|assignments}
        i {get|am} {easily |so easily |always |}{distracted|sidetracked}{ easily| all the time|}
        i {procrastinate|waste time|lose hours|waste hours|end up} {a lot|on youtube|on reddit|on social media|too much|all day|scrolling|on tiktok}
        i {should|have to|need to|want to|try to} {study|focus|concentrate|get work done|do my homework|stay on task|write my thesis|be productive|finish my thesis}
        {help me|i can't|i struggle to|it's hard to} {focus|concentrate|stay focused|stay on task|get things done|keep my attention on one thing}
        i {have|probably have} {adhd|add|a short attention span}
        i'm {a student|in school|in college|at university|studying for exams|writing my thesis|in high school}
        {homework|exams|school|finals|deadlines} {and|are|is} {coming up|stressful|all the time|every day}
        {youtube|social media|reddit|instagram|news} {distracts me|eats my time|is my weakness|pulls me in}
        it's for my {son|daughter|kid|child|kids|children}{ and homework|'s homework| for school|}""",
    "listen": """
        {read|speak} {the page|the text|articles|the news|it} {aloud|out loud|to me} {while i cook|when i'm tired|}
        i {like|love|prefer|want} to {listen|have things read to me|hear articles|listen to articles|be read to}
        {read|reads} {it |things |pages |articles |}{aloud|out loud|to me}
        i'm dyslexic
        i have dyslexia
        {reading is hard for me|i struggle with reading|long texts are hard for me}
        i {cook|drive|walk|clean|knit|work out} while {it reads|listening|i listen}
        i'm {learning english|not a native speaker} and want to hear it
        i'd rather listen than read""",
    "fun": """
        {make it|i want it|i want something|it should be|i like things} {fun|playful|beautiful|colorful|alive|cute|cozy|pretty|cheerful|lively|delightful}
        {surprise me|delight me|make me smile|cheer me up|i want to smile}
        {browsers|everything|other browsers} {are|is|look|looks} {so |all |}{boring|gray|grey|the same|ugly|dull|sterile}
        i {love|like} {color|animations|cute things|pretty things|beautiful design|personality}
        something with {personality|character|soul|charm}""",
    "calm_page": """
        i {like|love|prefer|want} {minimal design|simple things|clean pages|a simple browser|few buttons}
        {keep it|i want it|make it|i like things|i like it} {simple|plain|minimal|clean|bare|basic}
        {minimalist|minimal|nothing fancy|no frills|no gimmicks|just the basics|less is more}
        i {don't need|don't want|hate} {extras|animations|bells and whistles|fancy stuff|gimmicks|anything moving|cute stuff}
        {just a browser|just let me browse|only the page}
        as few buttons as possible""",
    "fast": """
        {just|it should be|i want it|make it|be|as} {fast|quick|speedy|snappy|instant}
        i {hate|can't stand|don't have time for} {waiting|slow pages|loading|slow browsers|spinners}
        {speed|speed is everything|fast pages|i'm impatient|no waiting}
        pages {should|have to|must} {open|load} {instantly|at once|right away|fast}
        {chrome|firefox|edge|safari} is {slow|too slow|getting slower|sluggish}""",
}

# Words that say it alone, or after such as "I want".
KEYS = {
    "dark": "dark, dark mode, night, darkness, late evenings, black, dim, midnight, night shift, glare",
    "light": "light mode, bright, daylight, white background",
    "large": "big letters, bigger text, large text, big text, large print, big buttons, readable, magnifier, bad eyes, old eyes, poor eyesight, small print, tiny text",
    "tabs": "lots of tabs, many tabs, too many tabs, tabs everywhere, hundreds of tabs, tab list, vertical tabs, forty pages open",
    "private": "privacy, private, anonymous, no tracking, less tracking, secure, no spying, spied on, doesn't spy, incognito, low profile, no ads following me, security, confidential",
    "quiet": "quiet, calm, peace, silence, no popups, no interruptions, no notifications, peaceful, pop up in my face, less noise",
    "resume": "same tabs as before, continue tomorrow, remember my tabs, everything remembered, where i stopped, my open pages again, reopen everything",
    "lean": "old computer, slow computer, old laptop, little memory, battery life, low memory, weak hardware, old pc, overheats, 4gb, from 2011, from 2014, too little ram, netbook",
    "mail": "gmail, google mail, my gmail inbox",
    "reading": "reading, articles, books, news, long reads, novels, wikipedia, newspapers, magazines, essays, blogs",
    "focus": "focus, concentration, studying, homework, exams, thesis, dissertation, school, study, procrastination, less distraction, deadlines, fewer distractions, productivity, writing my book",
    "listen": "read aloud, read to me, listening, dyslexia, dyslexic, hear articles, text to speech",
    "fun": "fun, soul, charm, beautiful, color, joy, something cute, playful, delight, whimsy, a smile",
    "calm_page": "simple, minimal, plain, clean, no frills, basic, minimalism, simplicity",
    "fast": "fast, quick, speed, fast and nothing else, instant, snappy, speedy, impatient, no waiting, lightning fast",
}
CARRY = ["", "", "", "", "i want ", "i need ", "i like ", "something ", "mostly ", "give me ", "it's about ", "i'm about ", "i love ", "all about ", "a browser with ", "a bit of ", "a browser that's ", "make it ", "just ", "only ", "i do want "]

# What the model should leave alone.
NOTHING = """
    i {compare|look up|find|check} {prices|products|hotels|things|the weather}
    {bills|groceries|tickets|the weather|banking|shopping|work stuff|family photos} and {bills|groceries|tickets|the weather|banking|shopping|music}
    i {never|always|usually|sometimes|keep} {travel|cook|sing|work late|forget things|try new things}
    i live {in|near} {paris|texas|berlin|the country|a small town|ohio|new york}
    i {play|do|study the history of|make} {the piano|chess|my taxes|yoga|old maps|pottery|music|video games|soccer}
    {stocks|sports|weather|scores|taxes|videos|travel|recipes|maps|photos}
    a browser {that works|for work|for my family|for everyday things|like the others}
    i {want|like|love|need} {to travel|to see the world|a holiday|coffee|a good day|my family|to cook|to try it|a browser}
    {something|anything|everything} {is fine|works|goes}
    i {end up|come back|keep going} {here|home|there} {all the time|a lot|every day}
    i like {cats|dogs|football|cooking|music|rockets|gardening|flowers|trains}
    i {watch|stream} {movies|films|youtube|netflix|football|shows}
    i {work|am} {in an office|a nurse|a developer|a designer|a teacher|in sales|retired|from home}
    i use it for {work|everything|shopping|banking|a bit of everything|email|maps|recipes}
    {hello|hi|hi there|hey|test|no idea|i don't know|whatever|nothing special|not sure|ok}
    i {buy|shop for} {clothes|shoes|plants|things}
    {online banking and bills|planning trips|booking flights|looking up recipes|chatting with friends}
    {my name is|i'm called|call me} {sam|alex|kim|maria|lee}
    i {build|make|code|design} {websites|apps|things}
    i {use|have} {windows|a mac|linux}
    what can you do
    i {moved|am coming|come|switched} from {chrome|brave|firefox|edge|safari}
    i {love|miss|use} {chrome|firefox|brave|edge|my old browser}
    it's {cold|raining|friday|early}"""

# Words that turn a wish around.
NOT = """
    i don't {have|keep|open} {many|a lot of|lots of} tabs => tabs
    i {only have|have|use|keep} {one|two|a few|three} tabs{ open|} => tabs
    i don't {need|want|like} {dark mode|dark themes|night mode} => dark
    i don't {need|want|like} {bigger|large|big|huge} {text|letters|fonts} => large
    i don't {care about|mind|worry about} {privacy|tracking|trackers|being tracked} => private
    i {love|like|want|need} {notifications|alerts} => quiet
    i don't mind {ads|notifications|interruptions|pop-ups} => quiet
    my {computer|laptop|pc} is {new|fast|powerful|brand new|great} => lean
    i have {plenty of|lots of|64 gb|enough} {ram|memory|of ram} => lean
    i don't {read|like reading|read much|like to read} => reading
    i don't {use|have|like} gmail => mail
    i {start fresh|want to start fresh|like a clean start} {every day|each time|every time} => resume
    don't {reopen|restore|remember|keep} {my tabs|anything|my session|old tabs} => resume
    i'm {very focused|good at focusing|never distracted} => focus
    i don't {get distracted|need help focusing|procrastinate} => focus
    i don't {want|need} {anything|things} read {aloud|to me|out loud} => listen
    {no|i don't use|i never use|not a fan of} {dark mode|the dark theme} => dark
    {not|nothing} {cute|playful|childish|silly} => fun
    my {eyes|eyesight|vision} {is|are} {fine|good|great|perfect} => large
    the text is {fine|fine as it is|good|big enough} => large"""

START = ["", "", "", "", "honestly ", "well ", "mostly ", "basically ", "so ", "hi, ", "look, ", "i guess ", "to be honest ", "i think ", "for me ", "please "]
JOIN = [" and ", ", ", ". ", " but ", "; ", " because ", ", also ", ". also, ", " - ", " so ", " plus "]
END = ["", "", "", "", ".", "!", " please", " thanks", " lol", " you know", " :)", " these days", " for work", " at home", " a lot"]


def spread(text):
    """All sentences of a clause with choices."""
    parts = re.split(r"\{([^}]*)\}", text.strip())
    options = [part.split("|") if index % 2 else [part] for index, part in enumerate(parts)]
    return ["".join(one) for one in itertools.product(*options)]


def lines(text):
    return [line.strip() for line in text.strip().splitlines()]


def words(text):
    """The same is in page.js."""
    text = text.lower().replace("’", "'").replace("pop ups", "popups").replace("pop-ups", "popups")
    return re.findall(r"[a-z0-9]+(?:'[a-z]+)?", text)[:80]


def place(text):
    """FNV-1a. The same is in page.js."""
    value = 0x811C9DC5
    for byte in text.encode():
        value = ((value ^ byte) * 0x01000193) & 0xFFFFFFFF
    return (value ^ (value >> 13)) & (SIZE - 1)


def parts(all_words):
    """Which parts a text has: the words, their beginnings, and pairs of near ones."""
    found = set()
    for index, word in enumerate(all_words):
        found.add(place(word))
        if len(word) > 5:
            found.add(place("^" + word[:5]))
        for distance in (1, 2):
            if index >= distance:
                found.add(place(f"{all_words[index - distance]} {distance} {word}"))
    return sorted(found)


def typo(random_, text):
    index = random_.randrange(1, len(text) - 1)
    kind = random_.randrange(3)
    if kind == 0:
        return text[:index] + text[index + 1:]
    if kind == 1:
        return text[:index] + text[index + 1] + text[index] + text[index + 2:]
    return text[:index] + text[index] + text[index:]


def sentences(names, count):
    random_ = random.Random(SEED)
    # A line of the lists above is as likely as any other, however many forms it has.
    by_name = {name: [spread(line) for line in lines(text)] for name, text in SAYS.items()}
    nothing = [spread(line) for line in lines(NOTHING)]
    turned = [(spread(line.split("=>")[0]), line.split("=>")[1].strip()) for line in lines(NOT)]
    def one(all_forms):
        return random_.choice(random_.choice(all_forms))

    keys = {name: text.split(", ") for name, text in KEYS.items()}

    def wish(name):
        if random_.random() < 0.3:
            return random_.choice(CARRY) + random_.choice(keys[name])
        return one(by_name[name])

    made = []
    for _ in range(count):
        clauses = []
        kind = random_.random()
        if kind < 0.22:
            clauses.append((one(nothing), set()))
        elif kind < 0.40:
            forms, _ = random_.choice(turned)
            clauses.append((random_.choice(forms), set()))
        else:
            name = random_.choice(names)
            clauses.append((wish(name), {name}))
        while random_.random() < 0.38 and len(clauses) < 4:
            if random_.random() < 0.3:
                clauses.append((one(nothing), set()))
            else:
                name = random_.choice(names)
                clauses.append((wish(name), {name}))
        random_.shuffle(clauses)
        text = random_.choice(START) + clauses[0][0]
        for clause, _ in clauses[1:]:
            text += random_.choice(JOIN) + clause
        text += random_.choice(END)
        if len(text) > 4 and random_.random() < 0.12:
            text = typo(random_, text)
        about = set().union(*(about for _, about in clauses))
        # "not bright" says both.
        made.append((text, [name in about for name in names]))
    return made


def matrix(texts):
    full = numpy.zeros((len(texts), SIZE), dtype=numpy.float32)
    for row, text in enumerate(texts):
        full[row, parts(words(text))] = 1
    return full


def train(names, made):
    targets = numpy.array([about for _, about in made], dtype=numpy.float32)
    random_ = numpy.random.default_rng(SEED)
    weights = numpy.zeros((SIZE, len(names)), dtype=numpy.float32)
    bias = numpy.full(len(names), -2, dtype=numpy.float32)
    moments = [numpy.zeros_like(weights), numpy.zeros_like(weights)]
    rows = [parts(words(text)) for text, _ in made]
    step = 0
    for _ in range(6):
        order = random_.permutation(len(made))
        for start in range(0, len(made), 256):
            step += 1
            chosen = order[start:start + 256]
            inputs = numpy.zeros((len(chosen), SIZE), dtype=numpy.float32)
            for row, index in enumerate(chosen):
                # Leaves parts out at random, so that no word alone carries it.
                inputs[row, rows[index]] = 1
            inputs *= random_.random(inputs.shape, dtype=numpy.float32) > 0.2
            guess = 1 / (1 + numpy.exp(-(inputs @ weights + bias)))
            error = (guess - targets[chosen]) / len(chosen)
            slope = inputs.T @ error + 3e-5 * weights
            moments[0] = 0.9 * moments[0] + 0.1 * slope
            moments[1] = 0.999 * moments[1] + 0.001 * slope**2
            size = numpy.sqrt(moments[1] / (1 - 0.999**step)) + 1e-8
            weights -= 0.03 * moments[0] / (1 - 0.9**step) / size
            bias -= 1.0 * error.sum(0)
    return weights, bias


def check(file, names, weights, bias):
    """Compares with the sentences written by hand, and prints each mistake."""
    right = missed = extra = exact = 0
    cases = [line.split("=>") for line in lines((HERE / file).read_text()) if "=>" in line]
    for text, wanted in cases:
        wanted = set(wanted.split())
        scores = (weights[parts(words(text))].sum(0) + bias)
        found = {name for name, score in zip(names, scores) if score > SURE}
        right += len(found & wanted)
        missed += len(wanted - found)
        extra += len(found - wanted)
        exact += found == wanted
        if found != wanted:
            print(f"  {text.strip()}\n    missed {sorted(wanted - found)}, too much {sorted(found - wanted)}")
    print(f"{exact} of {len(cases)} sentences exactly right; of the wishes, found {right}, missed {missed}, made up {extra}")


def main():
    names = list(SAYS)
    made = sentences(names, 40000)
    weights, bias = train(names, made)
    scale = float(numpy.abs(weights).max() / 127)
    small = numpy.round(weights / scale).astype(numpy.int8)
    for file in ["check.txt", "check-2.txt", "check-3.txt"]:
        check(file, names, small * scale, bias)
    text = base64.b64encode(small.tobytes()).decode()
    OUT.write_text(
        "// Made by tools/welcome/train.py, do not edit.\n\"use strict\";\n"
        f"const MODEL = {json.dumps({'names': names, 'sure': SURE, 'scale': round(scale, 6), 'bias': [round(float(b), 4) for b in bias]})};\n"
        f"MODEL.weights = \"{text}\";\n"
    )
    print(f"{OUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
