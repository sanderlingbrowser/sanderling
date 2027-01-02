// Runs in pages and, before their own script, in workers. Says once for each kind what is done with canvases and pictures.
(() => {
  const isPage = typeof document === 'object', told = new Set();
  // What workers write to their console does not reach every program.
  const channel = self.BroadcastChannel && new BroadcastChannel('canvases');
  if (isPage && channel) channel.onmessage = ({ data }) => console.info(data);
  const tell = (text) => {
    const line = `SPY draws ${isPage ? 'page' : 'worker ' + (self.name || '')} ${String(text).slice(0, 400)}`;
    if (!told.has(line) && told.size < 250) { told.add(line); if (isPage) console.info(line); else channel.postMessage(line); }
  };
  const nameOf = (it) => {
    if (it === null || typeof it !== 'object' && typeof it !== 'function') return typeof it === 'string' ? JSON.stringify(it.slice(0, 40)) : typeof it === 'number' ? 'n' : String(it);
    const name = it.constructor?.name ?? 'object';
    if (name === 'Object') { try { return '{' + Object.entries(it).slice(0, 12).map(([key, value]) => `${key}:${value && typeof value === 'object' ? value.constructor?.name : String(value).slice(0, 30)}`) + '}'; } catch { return '{}'; } }
    if (name === 'Array') return '[' + it.slice(0, 4).map(nameOf) + ']';
    return name + (it.videoWidth !== undefined ? ` ${it.videoWidth}x${it.videoHeight} ready ${it.readyState} paused ${it.paused}` : it.width !== undefined && typeof it.width === 'number' ? ` ${it.width}x${it.height}` : '');
  };
  const wrap = (type, names) => {
    const owner = self[type]?.prototype;
    if (!owner) return isPage && tell(`no ${type}`);
    for (const name of names) {
      const real = owner[name];
      if (typeof real !== 'function') { tell(`no ${type}.${name}`); continue; }
      owner[name] = function (...args) {
        const what = `${type}.${name}(${args.map(nameOf).join(', ')})`;
        let answer;
        try { answer = real.apply(this, args); } catch (error) { tell(`${what} threw ${error}`); throw error; }
        if (answer && typeof answer.then === 'function') answer.then((it) => tell(`${what} gave ${nameOf(it)}`), (error) => tell(`${what} refused ${error}`));
        else tell(`${what} = ${answer === null ? 'null' : typeof answer === 'object' ? nameOf(answer) : typeof answer}`);
        return answer;
      };
    }
  };
  wrap('HTMLCanvasElement', ['getContext', 'transferControlToOffscreen', 'captureStream']);
  wrap('OffscreenCanvas', ['getContext', 'transferToImageBitmap', 'convertToBlob']);
  for (const type of ['CanvasRenderingContext2D', 'OffscreenCanvasRenderingContext2D']) wrap(type, ['drawImage', 'putImageData', 'getImageData']);
  wrap('ImageBitmapRenderingContext', ['transferFromImageBitmap']);
  for (const type of ['WebGLRenderingContext', 'WebGL2RenderingContext']) wrap(type, ['texImage2D', 'texSubImage2D', 'getExtension', 'linkProgram', 'viewport', 'drawArrays', 'drawElements', 'readPixels']);
  wrap('HTMLVideoElement', ['play', 'pause', 'requestVideoFrameCallback']);
  wrap('ImageCapture', ['grabFrame', 'takePhoto']);
  wrap('Worker', ['postMessage']);
  if (self.WebAssembly) {
    const memoryOf = (imports) => Object.entries(imports ?? {}).flatMap(([place, all]) => Object.entries(all ?? {}).filter(([, it]) => it instanceof WebAssembly.Memory).map(([name, it]) => `${place}.${name} ${it.buffer.constructor.name} ${it.buffer.byteLength}`)).join();
    const about = (module, imports) => `${module instanceof WebAssembly.Module ? 'Module wants ' + WebAssembly.Module.imports(module).filter((it) => it.kind !== 'function').map((it) => JSON.stringify(it)) : nameOf(module) + ' ' + module?.byteLength} gets ${memoryOf(imports)}`;
    for (const name of ['compile', 'instantiate', 'compileStreaming', 'instantiateStreaming']) {
      const real = WebAssembly[name];
      WebAssembly[name] = function (module, imports, ...more) {
        const answer = real.call(WebAssembly, module, imports, ...more);
        answer.then(() => tell(`WebAssembly.${name} works ${about(module, imports)}`), (error) => { tell(`WebAssembly.${name} refused ${error}`); tell(`WebAssembly.${name} for ${about(module, imports)}`); });
        return answer;
      };
    }
    for (const name of ['Module', 'Instance', 'Memory']) WebAssembly[name] = new Proxy(WebAssembly[name], { construct(target, args, self2) {
      try { const made = Reflect.construct(target, args, self2); tell(`new WebAssembly.${name}(${args.map(nameOf)})`); return made; } catch (error) { tell(`new WebAssembly.${name}(${args.map(nameOf)}) threw ${error}`); throw error; }
    } });
  }
  wrap('MessagePort', ['postMessage']);
  if (!isPage) {
    const real = self.postMessage;
    self.postMessage = function (...args) { if (args[0]?.errorInfo) try { tell(`error info ${JSON.stringify(args[0]).slice(0, 390)}`); } catch {} tell(`says ${args.map(nameOf).join(', ')}`); return real.apply(self, args); };
    self.addEventListener('message', ({ data }) => tell(`hears ${nameOf(data)}`));
    for (const name of ['error', 'warn', 'log']) {
      const real = console[name];
      console[name] = function (...args) { tell(`console.${name} ${args.map((it) => it?.stack ?? (typeof it === 'string' ? it : nameOf(it))).join(' ')}`); return real.apply(this, args); };
    }
  }
  if (self.createImageBitmap) {
    const real = self.createImageBitmap;
    self.createImageBitmap = function (...args) {
      const answer = real.apply(this, args), what = `createImageBitmap(${args.map(nameOf).join(', ')})`;
      answer.then((it) => tell(`${what} gave ${nameOf(it)}`), (error) => tell(`${what} refused ${error}`));
      return answer;
    };
  }
  const media = isPage && Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'srcObject');
  if (media) Object.defineProperty(HTMLMediaElement.prototype, 'srcObject', { ...media, set(value) {
    tell(`${this.tagName} srcObject ${nameOf(value)}`);
    for (const name of ['loadedmetadata', 'canplay', 'playing', 'pause', 'error', 'stalled', 'resize', 'ended']) this.addEventListener(name, () => tell(`${this.tagName} ${name} ${nameOf(this)}`));
    media.set.call(this, value);
  } });
  self.addEventListener('error', (event) => tell(`error ${event.message} ${String(event.filename).slice(-60)}:${event.lineno}`));
  self.addEventListener('unhandledrejection', (event) => tell(`rejected ${event.reason?.stack ?? event.reason}`));
  if (!SPY_SOURCE || !self.Worker) return;
  // Zoom's workers come from blobs, so this script can go before them, and before theirs.
  const source = `{ const SPY_SOURCE = ${JSON.stringify(isPage ? SPY_SOURCE : '')}; ${SPY_SOURCE} }`;
  self.Worker = new Proxy(self.Worker, { construct(target, args, self2) {
    if (/^blob:/.test(args[0]) && args[1]?.type !== 'module') {
      try {
        const request = new XMLHttpRequest();
        request.open('GET', args[0], false);
        request.send();
        args = [URL.createObjectURL(new Blob([source, '\n', request.responseText], { type: 'text/javascript' })), args[1]];
      } catch (error) { tell(`worker as it is: ${error}`); }
    }
    const worker = Reflect.construct(target, args, self2);
    worker.addEventListener('error', (event) => tell(`worker ${args[1]?.name ?? ''} failed: ${event.message} ${event.lineno}`));
    worker.addEventListener('messageerror', () => tell(`worker ${args[1]?.name ?? ''} sent what cannot be read`));
    return worker;
  } });
})();
