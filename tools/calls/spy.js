// Runs in every page and frame before its own scripts. Says once for each name that it was asked for.
(() => {
  const told = new Set();
  const tell = (kind, text) => {
    const line = `SPY ${kind} ${String(text).slice(0, 1500)}`;
    if (!told.has(line) && told.size < 400) { told.add(line); console.info(line); }
  };
  const missing = ['AudioWorkletNode', 'AudioWorklet', 'VideoDecoder', 'VideoEncoder', 'AudioDecoder', 'AudioEncoder',
    'VideoFrame', 'EncodedVideoChunk', 'MediaStreamTrackProcessor', 'MediaStreamTrackGenerator', 'RTCRtpScriptTransform',
    'WebTransport', 'SharedArrayBuffer', 'DocumentPictureInPicture', 'CropTarget', 'CaptureController', 'IdleDetector',
    'ImageCapture', 'RTCEncodedVideoFrame', 'PressureObserver', 'EyeDropper', 'SpeechRecognition'].filter(name => !(name in self));
  tell('missing', missing.join(' '));
  if (self.RTCPeerConnection) {
    const Real = self.RTCPeerConnection;
    self.peers = [];
    self.RTCPeerConnection = new Proxy(Real, { construct(target, args, self2) {
      const peer = Reflect.construct(target, args, self2);
      tell('peer', JSON.stringify(args[0] || {}).replace(/"credential":"[^"]*"/g, '"credential":"..."'));
      self.peers.push(peer);
      for (const name of ['connectionstatechange', 'iceconnectionstatechange', 'signalingstatechange'])
        peer.addEventListener(name, () => tell('state', `${self.peers.indexOf(peer)} ${peer.connectionState} ${peer.iceConnectionState} ${peer.signalingState} ${Math.round(performance.now())}`));
      peer.addEventListener('track', e => tell('track', e.track.kind + ' ' + e.track.id));
      return peer;
    } });
  }
  const wrap = (owner, name, kind) => {
    const real = owner && owner[name];
    if (typeof real !== 'function') { if (owner) tell('without', `${kind}.${name}`); return; }
    owner[name] = function (...args) {
      let short = '';
      try { short = args.map(arg => arg && arg.sdp ? arg.type + ' ' + arg.sdp.length : typeof arg === 'object' ? JSON.stringify(arg) : String(arg)).join(', ').slice(0, 300); } catch {}
      tell('call', `${kind}.${name}(${short})`);
      for (const arg of args) if (arg && arg.sdp) tell('sdp', arg.type + ' ' + arg.sdp.replace(/\r\n/g, '|').slice(0, 1400));
      let answer;
      try { answer = real.apply(this, args); } catch (error) { tell('threw', `${kind}.${name}: ${error}`); throw error; }
      if (answer && typeof answer.then === 'function') answer.then(undefined, error => tell('refused', `${kind}.${name}: ${error}`));
      return answer;
    };
  };
  const peer = self.RTCPeerConnection && self.RTCPeerConnection.prototype;
  for (const name of ['createDataChannel', 'addTrack', 'addTransceiver', 'setLocalDescription', 'setRemoteDescription', 'addIceCandidate', 'createOffer', 'createAnswer']) wrap(peer, name, 'pc');
  for (const name of ['setParameters', 'replaceTrack', 'createEncodedStreams']) wrap(self.RTCRtpSender && RTCRtpSender.prototype, name, 'sender');
  wrap(self.RTCRtpReceiver && RTCRtpReceiver.prototype, 'createEncodedStreams', 'receiver');
  wrap(self.RTCRtpTransceiver && RTCRtpTransceiver.prototype, 'setCodecPreferences', 'transceiver');
  for (const name of ['getUserMedia', 'enumerateDevices', 'getDisplayMedia']) wrap(self.MediaDevices && MediaDevices.prototype, name, 'devices');
  wrap(self.MediaStreamTrack && MediaStreamTrack.prototype, 'applyConstraints', 'track');
  wrap(self.HTMLMediaElement && HTMLMediaElement.prototype, 'setSinkId', 'media');
  wrap(self.AudioWorklet && AudioWorklet.prototype, 'addModule', 'worklet');
  if (self.Worker) self.Worker = new Proxy(self.Worker, { construct(target, args, self2) { tell('worker', String(args[0]).slice(0, 120)); return Reflect.construct(target, args, self2); } });
  // Pages can forbid to run scripts from outside, so this tells by itself how the call goes.
  let rounds = 0;
  const measure = async () => {
    const films = [...document.querySelectorAll('video')].map(film => `${film.videoWidth}x${film.videoHeight}@${film.currentTime.toFixed(1)}${film.paused ? ' paused' : ''}`);
    const numbers = [];
    for (const peer of self.peers || []) {
      if (peer.connectionState === 'closed') continue;
      const list = [];
      (await peer.getStats()).forEach(one => {
        if (one.type === 'inbound-rtp' && one.packetsReceived) list.push(`in ${one.kind} ${one.packetsReceived}p lost ${one.packetsLost} frames ${one.framesDecoded ?? '-'} energy ${one.totalAudioEnergy ?? '-'}`);
        if (one.type === 'outbound-rtp' && one.packetsSent) list.push(`out ${one.kind} ${one.packetsSent}p frames ${one.framesEncoded ?? '-'}`);
      });
      numbers.push(`${peer.connectionState} ${peer.iceConnectionState}: ${list.join('; ')}`);
    }
    if (films.length || numbers.length) console.info(`SPY measure ${Math.round(performance.now() / 1000)} s ${films.join(' ')} | ${numbers.join(' | ')}`);
    if (++rounds < 40) setTimeout(() => measure().catch(() => {}), 20000);
  };
  setTimeout(() => measure().catch(() => {}), 15000);
  const query = self.Permissions && Permissions.prototype.query;
  if (query) Permissions.prototype.query = function (wanted) {
    const answer = query.call(this, wanted);
    answer.then(status => tell('permission', `${wanted && wanted.name} ${status.state}`), error => tell('permission', `${wanted && wanted.name} ${error}`));
    return answer;
  };
  const list = self.MediaDevices && MediaDevices.prototype.enumerateDevices;
  if (list) MediaDevices.prototype.enumerateDevices = function () {
    const answer = list.call(this);
    answer.then(found => tell('devices', JSON.stringify(found.map(one => [one.kind, one.deviceId.slice(0, 8), one.label]))));
    return answer;
  };
})();

// What videos there are, also in shadow trees, as the page's policy can keep others from looking.
if (self === top) setInterval(() => {
  const found = [];
  const look = (root) => {
    for (const element of root.querySelectorAll('*')) {
      if (element.shadowRoot) look(element.shadowRoot);
      if (!/^(VIDEO|CANVAS)$/.test(element.tagName)) continue;
      const box = element.getBoundingClientRect(), style = getComputedStyle(element);
      found.push([element.tagName, element.id, `${box.x | 0},${box.y | 0} ${box.width | 0}x${box.height | 0}`, element.videoWidth ?? element.width, element.paused, element.readyState,
        element.srcObject ? element.srcObject.getTracks().map((track) => track.kind + track.readyState + track.muted + track.enabled).join() : element.currentSrc, element.error?.message,
        style.display, style.visibility, style.opacity, style.transform, (element.currentTime ?? 0).toFixed(1), element.autoplay, element.parentNode?.className].join(' '));
    }
  };
  try { look(document); } catch (error) { found.push(String(error)); }
  if (found.length) console.log('SPY pictures ' + found.join(' | ').slice(0, 1200));
}, 15000);
