# Machine code that outlasts the browser

Status: on for web sites. Extensions neither get nor leave any.
`"machine_code_on_disk": "nothing"` in `settings.json`, or the switch among the settings, turns it off and deletes what
there is. `"choosy"` keeps only what saves enough for its room.

The optimizing compiler turns a function of a page into machine code once it has run often enough. That code goes when
the browser ends, and the next day the same functions of the same scripts are compiled again. Here the browser keeps
the code of scripts that a site loads again and again in its profile, and gives it to the next process of that site.

## What there was before

1. `js::keep_machine_code` (`kept.rs`, `Library`): one file for each extension, `DATA/code/ID.code`, read and written
   by the process that runs the script. The browser process calls it at the start. Pages of extensions run in page
   processes, which never call it and could not open the file, so this has no effect while the sandbox is on, which it
   is unless a user turns it off.
2. `kept.rs`, `Again`: machine code of scripts with `http` and `https` addresses that a process loads for the second
   time. A function is found by the SHA-256 of its bytecode and of all else that its machine code depends on
   (`Nature`). Nothing is kept of a script at its first load: code to be kept may take nothing for granted about
   objects, which is slower until the function is compiled again.
3. `code_store.rs` in the constellation: hands what (2) has to the next process of the same site, through the browser.
   In memory only, 16 MB for a site and 48 MB in all.

## What is new

`code_files.rs` in the constellation is a second storey under (3). The page process gives the same bytes as before,
and a second list with only what may last. The browser seals that and writes it. When the first page of a site asks for
machine code and there is none in memory, the browser reads the file, opens the seal and hands on the bytes.

    page process (no files, no network)          browser process (trusted)                    disk
    compile -> Kept -> give() -- StoreMachineCode --> Gateway decides the site
                                                      Rights -> CodeStore (memory)
                                                             -> CodeFiles: seal --------------> FILE
    take_later() <------------ StoredMachineCode -- open the seal, all or nothing <------------ FILE
    parse, copy into memory that is then made executable (never writable at the same time)

- What it costs to learn: visit 1 notes that the script was seen. Visit 2 compiles code that can be kept, and keeps it.
  Visit 3 is the first that can save anything.
- `all` keeps every function that was compiled for a script that came again. `choosy` leaves out what took under
  0.1 ms to compile or was not called for three writers, puts what saves most for its size first, and evicts whole
  sites by (time saved) x (uses) / (size), ageing, instead of by last use.
- When a site changes a script, the new one gets the functions of the script on the disk that is nearest in length (within
  an eighth), if nobody knows it yet. A function is only used if its bytecode is the same, as always. The bytecode has no
  names of variables in it, so a new build of the same source with other short names still matches.
- Of each function up to two forms are kept, one after the other: the first, simple code, and in its place the better code
  that it gets once it was seen to run often. Both are for any page. Only after many more samples a page makes its own.
- Bytecode is not kept. See "Bytecode" below.

## Who is trusted with what

| Party | Trusted? | Consequence |
|---|---|---|
| Browser process | yes | decides whose code is whose, holds the keys, is the only one that touches the files |
| Page process | no, it may be taken over by its page | can only give code for its own site, and gets only that |
| Files | no | sealed with AES-256-GCM under a key made for this profile; anything not sealed here is deleted |
| Another program running as the same user | not defended against | it can already change the browser or its settings |
| Server of a site, network | no | only `https`; what it sends is compiled as always, it cannot send machine code |

**A digest is not proof.** The SHA-256 of a function's bytecode only finds the right function. That the bytes are the
compiler's work rests on where they came from: a process of the same site gave them to the browser over its own
channel, and nobody without the profile's key changed them since. A digest that a page process claims is not believed
to say anything about the machine code beside it.

## How each requirement is met

| Requirement | How |
|---|---|
| Sandbox stays | Page processes get no new right, no file and no path. Without the sandbox nothing is written or read |
| Isolation of sites | The gateway takes the site from its own records (`Rights`), never from the message. A process that had pages of two sites, a sandboxed frame or an untrusted page is barred from both |
| Top-level site | Only processes whose page is that site's own, first party: a frame of another site leaves and gets nothing. So there is no entry that two top-level sites share. In memory, what such frames leave is apart from what the site's own tabs leave, which would hand it on |
| Write xor execute | Unchanged: bytes are copied to writable pages, which are then made executable and never writable again |
| Where it comes from | Sealed by the browser with a key that is random for each profile and wrapped by the system's key store on Windows and macOS (on Linux a file that only the user can read, like the cookies) |
| No more rights | Kept code is called through the same entry as code made here, in the same process with the same rights |
| Extensions | None for now: `Rights::owner_of_lasting_code` names sites only. For the day that changes: the seal of an extension's file names its version (digest of its folder and manifest). The file is deleted when the extension is replaced, removed or switched off. An unpacked extension whose files change while its manifest stays keeps its code, of which only functions that are the same are used |
| Extensions apart | Another kind of owner, in the file's name, its seal and the message; only scripts with `chrome-extension://` addresses count there, and only `https://` ones for sites |
| Profiles apart | Other folder and other key; a file copied from another profile does not open |
| Same program, compiler, processor, settings | The seal covers a digest over the engine's sources, the version, size and time of the program, the target, the processor's features and all compiler settings. All or nothing: anything else is deleted unread |
| Incomplete or changed files | Written under another name and then renamed; AES-GCM refuses every changed, cut or swapped file. The name of the owner is part of the seal, so a file moved to another name does not open either |
| No addresses or user data | Kept code is made in a mode in which the compiler embeds no address of an object, shape or realm; references go through tables that the function's constants fill anew. The file holds digests, machine code, relocation numbers and costs, and no text. Numbers that are in a script can be in its machine code (an amount in a JSONP answer, say); the seal hides them |
| Fall back | Every doubt means no answer, and the page compiles as always |
| Off means off | With the setting off, or `"machine_code": false`, the folder is deleted at the start and the messages carry the same as before |

After a crash of a process with kept code, what its site or extension had is deleted, and nothing is taken from it until
the next start of the browser, so code that crashes cannot do so again and again.

## What it says about the user

- Names of files are the first 16 bytes of an HMAC-SHA-256 of the owner under a second key. Whoever has the folder but
  not the key cannot test whether a site is in it. The number, sizes and times of files can be seen.
- The index (sizes, order of use, counts) is sealed as well. It holds no addresses, and of times only the day on
  which the code of a site began.
- Private windows never read or write files. Their process has no folder.
- Clearing the history or the cached files, also by an extension, and deleting a site's data delete the files too. If the
  store cannot be opened, as the system's key is locked, all of it is deleted, since nothing in it could be later. Processes that were running at that moment
  can no longer leave any, neither on the disk nor in memory, from where the next process would write it again.
- A script whose answer said `Cache-Control: no-store` is never kept, also not by a later process that got its code from memory, nor is one inside a page, from `data:` or
  `blob:`, one that a script wrote, `eval` or `new Function`, nor anything over `http`.
- Counters are only printed, to the program's error output, if `SANDERLING_MACHINE_CODE_COUNTS` is set. Nothing is sent.

## Limits

128 MB for a profile unless `"machine_code_megabytes"` says otherwise, 16 MB for a site, 512 scripts and of these 64 with
code for a process. What a site gives is written at most every 10 seconds and 16 times a run.

## Bytecode

Keeping bytecode too would save reading a script. How much that is was not measured. The engine has no
form of it that can be written down: a unit holds shared pointers to its constants, scopes and source, and functions
are made into bytecode when first called. It would also be a new parser for bytes that a page process made, for
instructions that the interpreter trusts. It is not part of this experiment.

## What it brings

100 local sites, fourth start, ten paired rounds: 19 % less CPU time of the whole browser (95 % interval 18.5 to 19.8 %), 48 % less
for compiling, 0.7 % more memory (-1.8 to 3.0 %), 62 MB on the disk. The second start costs 10 % more, the third is the first
that saves. The typical page opens no sooner. Three of four real sites compile so little that nothing clear is saved.
Energy was not measured. How to repeat it: tools/kept-code/README.md.
