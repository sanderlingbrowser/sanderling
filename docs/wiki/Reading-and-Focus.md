# Reading, listening and focus

Three things came with preview.33 that belong together: a mode that shows a story as a book, a voice that reads aloud, and a mode that asks whether a page still belongs to your homework. Two of them rest on trained models. Those run on your own computer.

## Models that are fetched when they are used

A browser sees what people read, what they have read to them and what they work on. It should keep that to itself. So there is no server of ours that knows any of it.

The models aren't in the installer either, as most people will never use all of them:

| For | Model | Made by | Licence | Download |
|---|---|---|---|---|
| Reading aloud | [Phonon 31M, English](https://huggingface.co/gradium/phonon-31m-en) | Gradium | Apache 2.0 | 66 MB |
| Homework mode | [bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5) | BAAI | MIT | 34 MB |
| [Avatars](Browser-Shell.md#profiles) | Five, which the [release notes](https://github.com/sanderlingbrowser/sanderling/releases/tag/v0.1.0-preview.33) name | | | 491 MB |

Each is fetched once, after you have started the feature and been asked ([model_files.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/model_files.rs)).

- **They come from our own releases** on GitHub and not from the site of the makers, which then doesn't learn who uses what. GitHub sees the network address, as with every download, and which file it is.
- **The program knows the size and the SHA-256 of each file.** Other bytes are thrown away. A file gets its name only when it is whole and right.

What runs them is Rust. The network behind the homework mode needs few kinds of sums, so [one file of ours](https://github.com/sanderlingbrowser/sanderling/blob/main/focus/src/model.rs) has them all, with about 450 lines. It keeps its numbers with 8 bits, each row with a scale of its own, in a quarter of the published size. For the voice we took two crates of others, and cut away what we don't use.

## Read Mode

F9, or the small book in the address bar, opens the story of a page as a book: two pages side by side, and nothing around it. It keeps your place, also over a restart.

### Finding the story

No page says reliably where its story is. [extract.js](https://github.com/sanderlingbrowser/sanderling/blob/main/src/reader/extract.js) finds it in four steps:

1. **Weigh the writing.** Every paragraph with enough letters gives its length to all the boxes around it. Paragraphs that are mostly links, and those in menus, footers and comments, give nothing.
2. **Listen to the page.** If it marks something as its article, and that holds at least 40 % of the writing, the search begins there. The condition is needed because some pages mark every teaser as an article.
3. **Go down.** As long as a single child has nearly all of the writing, go into it. What remains is the smallest box that has the whole story.
4. **Throw out the neighbours.** Newsletter boxes, lists of related stories and buttons for sharing sit in the middle of stories. They are known by their names and by being mostly links. But only what is less than a quarter of the whole may go, so a story whose box has an unlucky name survives.

On 56 saved pages of real sites nearly all stories came out complete, in 10 to 60 ms each.

There was one more choice: a page with less than 400 letters has no story. Then the button says so, which is better than a book with a cookie notice in it.

### A border in the middle

The script that looks for the story runs inside the page. So the page can change every function it uses, and the answer may be anything.

That is fine, because the answer isn't trusted. `Story::read` in [mod.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/reader/mod.rs) lets through text, web addresses and some kinds of pictures, with limits on their number, their size and how deep they lie in each other. HTML isn't among the things that can be said at all. The reader builds its own elements and puts the text into them. The worst that a page can do is to spoil its own story.

```mermaid
flowchart LR
    A[Web page, its own process] -->|JSON, not trusted| B[Story::read in the browser]
    B -->|only text and addresses| C[The book, a process of its own]
    C -->|read, pause, next| D[Voice]
    B -->|the same text| D
```

The voice gets its text from the checked story, not from the page with the book. And the book can ask only the few things that a book needs.

### Small things that took long

- **Two typefaces**, Literata and Atkinson Hyperlegible, 285 KB together. The second was made for people who see poorly.
- **Turning while it reads.** The pages turn with the voice. Who turns to another page on purpose stays there, until the voice comes along or they ask for it.
- **What isn't read aloud:** code, tables, captions and the numbers of footnotes.
- **What is kept:** the last 500 places, encrypted like the history. Private windows keep none, and clearing the history clears them.

## The voice

A right click on selected text offers Read aloud, and [Read Mode](#read-mode) has a loudspeaker. The voice is called Juniper, and four others are in the settings.

**Choosing it.** We compared open voices by how people had rated them without knowing which was which, and by size. The one we took was both good and small. Its English version has the Apache 2.0 licence. Its other languages have a licence that forbids commercial use, so Sanderling speaks only English for now, and the button is missing on stories in other languages.

**One process for one job.** Text becomes sound in a process of its own. It gets the files of the voice as memory from the browser, and everything else through its channels. It can open no files and has no network. When it says nothing for 30 seconds, it is ended.

```mermaid
flowchart LR
    P[Selected text or story] --> S[Cut into sentences]
    S --> Q[Three sentences ahead]
    Q --> V[Voice process, no files, no network]
    V --> O[Sound output]
    O --> M[Mark the sentence that is heard]
```

**Sentences.** Cutting a text at full stops isn't enough. "Dr. Smith" isn't two sentences. A single word alone sounds odd, so it is spoken with the sentence after it. A list without any full stop is cut after about half a minute of speech. The pieces are kept as places in the text, so that the page can mark exactly what is heard.

**Speed.** On a Linux machine with four cores, the first sound comes after about 0.3 seconds, and the voice works 5 to 10 times faster than it speaks. One change about doubled that speed: the program looks at run time whether the processor knows AVX2, and uses it. Three sentences are made ahead. The process needs about 300 MB while it reads, and nothing afterwards.

**A rule from before the first line of code:** nothing starts to speak by itself.

## The homework mode

Somebody says what they work on, in their own words. When a page looks like something else, the browser asks. There are three answers: back to work, take five minutes, and yes, it's for my work. Nothing is blocked.

### Not a list of bad sites

A list would be simple and wrong. For a report about rocket fuel, a video of a rocket launch is work. A game about rockets isn't, although the words are the same. The same site has both.

So a model turns texts into 384 numbers each, in such a way that texts about the same things have similar numbers. The title, the description and the words of a search are compared with the work on one side and with fourteen pastimes on the other, such as "playing a video game online" and "celebrity gossip and social media feed". A page has to be closer to the work than to all of them.

The model knows words, but not places. It can't know that one site is made for playing and another for handing in homework. For that there are two lists of well-known sites. A tool, such as mail or a school's portal, belongs to every work. A site for playing has to be clearly closer to the work than others.

### When in doubt, say nothing

A wrong question is worse than a missed one. Who is asked three times about pages they need will switch the mode off. So the line is set a little on the quiet side. Here is how often it is wrong:

| Pages | Right ones questioned | Wrong ones missed |
| --- | --- | --- |
| 168 written by hand, also used to tune it | 0 of 99 | 3 of 69 |
| 635 titles of videos, used to tune it | 8 of 330 | 22 of 305 |
| 316 more titles, only the limit was chosen after seeing them | 6 of 160 | 28 of 156 |

The third row is the honest one. The wrong videos in it were picked to be hard, such as scenes from a film about a raccoon with a rocket for a report on rockets.

An answer teaches it something. A page that somebody has allowed counts almost like the work itself, and so do pages like it.

### It is no lock

A page can say anything about itself, and a page that claims to be about rocket fuel gets through. We accept that, because the only thing that depends on it is a question. Nobody should think that this mode can keep a child from a site.

Judging takes 20 to 70 milliseconds on a busy cloud machine, on a thread of its own, 0.7 seconds after the title has settled. Pages never wait for it. The model is loaded when the mode starts, and let go when it ends.

## What is left

- **Other languages.** The voice and the homework mode understand English. The voice's makers offer others, under a licence that we can't use.
- **Times on ordinary computers.** Ours are from cloud machines with four cores.
- **Wrong questions.** The homework mode was tuned on English titles for a few kinds of work. [Reports](https://github.com/sanderlingbrowser/sanderling/issues/new/choose) help most.
