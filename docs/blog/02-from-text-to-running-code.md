# From text to running code

*Inside Sanderling's engines, part 2 of 7. [All posts](README.md)*

A large website sends megabytes of JavaScript, and most of the functions in it never run. The engine still has to look at every character, because a missing bracket at the end makes the whole script invalid.

So the first job of a JavaScript engine on the web is to do as little as possible with a lot of text, quickly.

## Reading one script on several cores

A parser reads from left to right, and what a character means depends on everything before it. That makes parsing hard to split up. If you jump into the middle of a file, you cannot tell whether you are in a function, a string or a comment.

We guess, in a way that cannot go wrong. For scripts over 96 KB, a fast scan runs through the text and looks for places where a statement *seems* to start. It cuts the text there, and other threads parse the pieces while the scan is still going.

Meanwhile the real parser starts at the top. Whenever it reaches a place where a piece begins, it checks that the piece was parsed under the right conditions, takes the finished statements, and skips ahead.

```mermaid
sequenceDiagram
  participant S as Scan
  participant T as Other threads
  participant P as Parser
  S->>T: a piece seems to start here
  T->>T: parse the piece
  P->>P: parse from the top
  P->>T: I am where that piece starts
  T-->>P: its finished statements
  P->>P: go on behind it
```

If the scan was wrong, the parser never arrives at that place while expecting a statement, so it never asks for the piece. The work is wasted, but the result is always the tree that one thread would have made alone. The code is in [pieces.rs](../../js/crates/j8compiler/src/js/pieces.rs).

## Leaving most of it for later

The first pass checks the whole script and works out which name belongs to which variable. It writes code only for what runs at once. Every other function becomes a stub: a place in the text, and the scopes around it.

When a function is called for the first time, we compile it. The tricky question is what to do with the syntax tree until then. It is many times as large as the text it came from. Keeping it wastes memory, and throwing it away means parsing again.

We keep it while the script first runs, because most of the functions it needs are called then. Afterwards the tree goes, and a function called later is parsed again on its own. What the first pass found out about names is stored by position in the text, so it still fits the new tree. [lazy.rs](../../js/crates/j8compiler/src/js/lazy.rs) has the details.

Scripts of 32 KB and more are compiled away from the page's main thread, so the page can go on while they are read.

## One instruction set for two languages

The compiler's output is bytecode: simple instructions for a machine that does not exist. In j8's design, which we kept, each instruction is a 64-bit word. It usually names a register for the result and two for the inputs.

```
add   r3, r1, r2      ; r3 = r1 + r2, by JavaScript's rules
```

JavaScript and WebAssembly use the same set, each with its own instructions for what differs. `Add` adds two JavaScript values, which may be text. `Add32` adds two 32-bit integers, and nothing else.

An interpreter runs this bytecode. Without any machine code, our engine scored 2,613 in Octane, and with it 8,696. Everything starts in the interpreter, so it matters even for code that is compiled later.

## Remembering where things are

What does `point.x` cost? By the letter of the standard, it is a search by name through an object, and then through its prototypes. Every fast engine avoids that search in the same way, and so do we.

Objects that got the same properties in the same order share a *shape*, a description of what is where. The object itself holds only the values. Each instruction that reads a property remembers the shape it saw last, and where the value was. If the next object has the same shape, one comparison replaces the whole search.

On web pages the property is often not on the object at all. `addEventListener` sits five prototypes above an ordinary element, so our caches follow a chain of up to six. They also remember that something was *not* there, because scripts ask for missing properties all the time.

These caches do a second job. After a function has run a few hundred times, they are a record of what its instructions really met. The compiler in the next post lives on that record.

## Following the standard, except once

[test262](https://github.com/tc39/test262) is the official collection of tests for JavaScript. Since preview.20 our engine passes 54,110 of the 54,111 tests in the version we use. In preview.19 it passed all of them, and that was the worse browser. Real sites contain this pattern, in strict code:

```js
ads = window.ads || (window.ads = [])
```

By the standard, this throws an error if `ads` did not exist before the line began. V8 looks for the variable only when it writes to it, and by then the right side has created it. Scripts on real sites rely on that, so they stopped in our browser and ran in Chrome. Now we do what V8 does, and fail that one test on purpose.

**Next:** [A compiler that never has to back out](03-a-compiler-that-never-backs-out.md)
