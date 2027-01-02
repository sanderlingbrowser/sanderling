# Scenes from text

An empty tab of 0.2 asks how you are, and makes a landscape out of the answer, the hour, the season and the moon. Nobody has seen it before, and it isn't a film or a picture that we ship. It is a few lines of description, drawn on your computer. This page is about how that works, what it costs, and what it may not do.

A good photograph for a large screen is easily a megabyte or more, and everybody has the same ones. A description is smaller, sharp on every screen, and can be different each time. The price is paid in drawing.

```mermaid
flowchart LR
    A[Your words] --> M[A model of 1.1 MB]
    M -->|feelings and topics, no words| D[Description]
    T[Hour, season, moon] --> D
    D --> Q[Quick picture, a shader]
    D --> F[Slow picture, traced light]
    Q --> P[New tab]
    F --> P
    P --> C[Colours of the tabs]
```

## Understanding the answer

[A network of our own](https://github.com/sanderlingbrowser/sanderling/blob/main/src/mood/classify.rs) reads the answer in far less than a millisecond. Each word is 64 numbers. Two layers look at words next to each other, so that "not great" is something else than "great", and a last one chooses among twelve feelings. We began with published word vectors, [potion-base-2M](https://huggingface.co/minishlab/potion-base-2M) from The Minish Lab, and trained on Google's [GoEmotions](https://github.com/google-research/google-research/tree/master/goemotions) and on sentences that a script puts together. [The scripts](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/mood-model/README.md) are public.

**What you typed is gone once it is understood.** What stays is how much of it was which feeling, and about what. That lies in the memory of the process until the day is over, which is at four in the morning. Neither the disk nor the network sees it, and no site learns of it.

Three rules were harder to get right than the model:

- **Danger comes before everything.** Somebody who seems to be in danger gets words and a way to people who help, and no landscape. A list of phrases, also in other languages, counts whatever the model says. Help that nobody needed does less harm than help that didn't come.
- **The heading may only say what the picture shows.** "Your garden, in full bloom" stands there only if a garden does. Our test: somebody who doesn't know the words has to be able to say the same of the picture. An early version answered a sentence about a garden with a meadow and a mountain. It was pretty, and it showed that the browser hadn't listened.
- **Cheerful at the wrong time is cruel.** "I lost my garden" has the same noun. So one hard word, or a "not", "without" or "missed", is enough, and nothing is shown or said about the thing. It is rather one word too many on that list.

## A description can't be wrong

[A description](https://github.com/sanderlingbrowser/sanderling/blob/main/src/mood/look.rs) says one thing per line:

```text
sky #0b1030 to #4a3560
clouds .1 #8a90b8
stars 1
moon .22 .8 size .03 #dfe8ff glow .5 full .6
land #6d4234 high .34 rough .75 steps 1
```

It is data and never code. Nothing in it can run, every number is kept within its limits, and lines that make no sense are left out. So a bad description gives a poorer picture and nothing worse.

There is no list of scenes either. Lights are mixed and turned, and each kind of place has ranges and not numbers ([make.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/mood/make.rs)).

## Growing the land

Noise makes hills that look like noise. So [the mountains](https://github.com/sanderlingbrowser/sanderling/blob/main/src/mood/peaks.rs) are made the way rain makes them: the ground rises, water runs down the steepest way, and it cuts deeper the more of it comes together. Slopes that are too steep slide. What remains has ridges and gullies that fit together.

[Trees](https://github.com/sanderlingbrowser/sanderling/blob/main/src/mood/trees.rs) grow by rules too. A stem puts out boughs, those put out branches and twigs, and the shoots bend toward the light. No two have a bough in the same place.

[Waves](https://github.com/sanderlingbrowser/sanderling/blob/main/film/src/water.rs) come from the equations for shallow water, solved on a grid. They steepen, break, run up the sand and leave foam that is carried along. They have run for a while before the picture is taken, so it is a moment that the water really had. All of it follows published mathematics, and the sources are named in the code.

## Two pictures, a quick one and a slow one

**The quick one** is [a shader](https://github.com/sanderlingbrowser/sanderling/blob/main/src/start_page/scene.frag) of 44 KB, which works out the colour of each pixel from its place and the time. It is there at once and its water moves. It watches how long it takes, and draws coarser if that is too much. 45 seconds after you were last there, it comes to rest, so that an open empty tab costs no work.

**The slow one** follows the light, as films do. The crate [film](https://github.com/sanderlingbrowser/sanderling/blob/main/film/src/tracer.rs) runs on the graphics card, through the same library as our WebGL. For each pixel it sends a path into the scene, lets it bounce, and adds up what it meets. It does this again and again, and each round takes away some of the noise.

A browser that makes the mouse stutter for the sake of a picture has failed. So [the thread that asks for it](https://github.com/sanderlingbrowser/sanderling/blob/main/src/start_page/film.rs) has more rules about leaving things alone than about drawing:

- **Small portions.** The card works for about 7 ms, and then it is free for the page for up to 3.
- **Small first.** The first picture has a quarter of the pixels. It also shows how fast the card is, and so how large the next one can be.
- **An end.** 15 seconds at most, or 400 looks at every pixel. Then the next scene is made ahead, and after that the card is left alone.
- **A mark on the disk.** Some drivers fall over, and take the browser with them. So a small file is written before the card starts, and removed after the first picture. If it is still there at the next start, this version doesn't try again.
- **No card, no tracing.** Where the processor would have to do the card's work, the quick picture stays.

## Words on any picture

Light text has to be readable in front of snow as well as night. We don't darken everything to be safe. [shade.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/start_page/shade.rs) looks at the real pixels behind the words, and puts just as much shade there as a contrast of 4.7 needs. The accessibility guidelines ask for 4.5, and the picture still changes a little. Two pixels in a hundred may be brighter, as a star takes nothing away from a word. The shade is a deep tone of the sky. A grey one looked like fog.

## What is left

- **The first tab without a graphics card.** The window stands still for about 6 to 7 seconds while the shader is prepared. That has to move to another thread.
- **Memory.** While a scene is made, the browser took about 525 MB on one Windows PC, and about 200 once it was there. In one of 44 starts it was 1.7 GB, and most of it stayed. We don't know why yet.
- **Cities** are still drawn by the quick shader only.
- **Other languages.** The model knows English. Only the phrases about danger know more.
