/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://streams.spec.whatwg.org/#readablestream

[Exposed=*, Transferable]
interface _ReadableStream {
  [Throws]
  constructor(optional object underlyingSource, optional QueuingStrategy strategy = {});

  // [Throws]
  // static ReadableStream from(any asyncIterable);

  readonly attribute boolean locked;

  [NewObject]
  Promise<undefined> cancel(optional any reason);

  [Throws]
  ReadableStreamReader getReader(optional ReadableStreamGetReaderOptions options = {});

  [Throws]
  ReadableStream pipeThrough(ReadableWritablePair transform, optional StreamPipeOptions options = {});

  [NewObject]
  Promise<undefined> pipeTo(WritableStream destination, optional StreamPipeOptions options = {});

  [Throws]
  sequence<ReadableStream> tee();

  // Sanderling: written out, as the generator has no async iterables. In the specification:
  // [GenerateReturnMethod]
  // async iterable<any>(optional ReadableStreamIteratorOptions options = {});
  [Alias="@@asyncIterator", Throws]
  ReadableStreamAsyncIterator values(optional ReadableStreamIteratorOptions options = {});
};

enum ReadableStreamType { "bytes" };

enum ReadableStreamReaderMode { "byob" };

dictionary ReadableStreamGetReaderOptions {
  ReadableStreamReaderMode mode;
};

dictionary ReadableStreamIteratorOptions {
  boolean preventCancel = false;
};

// Sanderling: what `values()` gives. Its prototype inherits from %AsyncIteratorPrototype% (see codegen.py).
// https://streams.spec.whatwg.org/#rs-asynciterator
[LegacyNoInterfaceObject, Exposed=*]
interface ReadableStreamAsyncIterator {
  [NewObject]
  Promise<any> next();
  [NewObject]
  Promise<any> return(optional any value);
};

dictionary ReadableWritablePair {
  required ReadableStream readable;
  required WritableStream writable;
};

dictionary StreamPipeOptions {
  boolean preventClose = false;
  boolean preventAbort = false;
  boolean preventCancel = false;
  AbortSignal signal;
};
