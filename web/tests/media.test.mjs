import test from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_AUDIO_CONSTRAINTS, MediaManager } from '../call/media.js';

function makeFakeTrack(kind, id) {
  const listeners = new Map();
  return {
    kind,
    id,
    enabled: true,
    stopped: false,
    addEventListener(type, fn) {
      listeners.set(type, fn);
    },
    removeEventListener(type) {
      listeners.delete(type);
    },
    dispatchEnded() {
      const fn = listeners.get('ended');
      if (fn) fn();
    },
    stop() {
      this.stopped = true;
    },
  };
}

function makeFakeStream(tracks) {
  const list = [...tracks];
  return {
    getTracks: () => [...list],
    getAudioTracks: () => list.filter((t) => t.kind === 'audio'),
    getVideoTracks: () => list.filter((t) => t.kind === 'video'),
    addTrack: (t) => list.push(t),
    removeTrack: (t) => {
      const idx = list.indexOf(t);
      if (idx >= 0) list.splice(idx, 1);
    },
  };
}

test('MediaManager requests AEC/NS/AGC constraints and toggles mute', async () => {
  const capturedConstraints = [];
  const audioTrack = makeFakeTrack('audio', 'mic-1');
  const videoTrack = makeFakeTrack('video', 'cam-1');
  const fakeMediaDevices = {
    async getUserMedia(constraints) {
      capturedConstraints.push(constraints);
      return makeFakeStream([audioTrack, videoTrack]);
    },
  };

  const mgr = new MediaManager({ mediaDevices: fakeMediaDevices });
  assert.equal(mgr.audioMuted, true);
  assert.equal(mgr.videoMuted, true);
  await mgr.startLocalMedia();

  assert.equal(capturedConstraints.length, 1);
  assert.deepEqual(capturedConstraints[0].audio, DEFAULT_AUDIO_CONSTRAINTS);
  assert.equal(DEFAULT_AUDIO_CONSTRAINTS.echoCancellation, true);
  assert.equal(DEFAULT_AUDIO_CONSTRAINTS.noiseSuppression, true);
  assert.equal(DEFAULT_AUDIO_CONSTRAINTS.autoGainControl, true);

  // Fail-closed muted-default join: both mic and camera tracks start disabled.
  assert.equal(mgr.audioMuted, true);
  assert.equal(audioTrack.enabled, false);
  assert.equal(mgr.videoMuted, true);
  assert.equal(videoTrack.enabled, false);

  assert.deepEqual(mgr.toggleAudioMute(), { audioMuted: false });
  assert.equal(audioTrack.enabled, true);
  assert.deepEqual(mgr.toggleAudioMute(), { audioMuted: true });
  assert.equal(audioTrack.enabled, false);

  assert.deepEqual(mgr.toggleVideoMute(), { videoMuted: false });
  assert.equal(videoTrack.enabled, true);
  assert.deepEqual(mgr.toggleVideoMute(), { videoMuted: true });
  assert.equal(videoTrack.enabled, false);
});

test('MediaManager fans out replaceTrack across all peer senders and reverts on screen share ended', async () => {
  const audio1 = makeFakeTrack('audio', 'mic-1');
  const cam1 = makeFakeTrack('video', 'cam-1');
  const audio2 = makeFakeTrack('audio', 'mic-2');
  const screen1 = makeFakeTrack('video', 'screen-1');

  const fakeMediaDevices = {
    async getUserMedia(constraints) {
      if (constraints.audio && constraints.audio.deviceId?.exact === 'mic-2') {
        return makeFakeStream([audio2]);
      }
      return makeFakeStream([audio1, cam1]);
    },
    async getDisplayMedia() {
      return makeFakeStream([screen1]);
    },
  };

  const mgr = new MediaManager({ mediaDevices: fakeMediaDevices });
  await mgr.startLocalMedia();

  const audioSenders = [
    { track: audio1, async replaceTrack(t) { this.track = t; } },
    { track: audio1, async replaceTrack(t) { this.track = t; } },
  ];
  const videoSenders = [
    { track: cam1, async replaceTrack(t) { this.track = t; } },
    { track: cam1, async replaceTrack(t) { this.track = t; } },
  ];

  await mgr.switchAudioDevice('mic-2', audioSenders);
  assert.equal(audioSenders[0].track, audio2);
  assert.equal(audioSenders[1].track, audio2);
  assert.equal(audio1.stopped, true);

  let reverted = false;
  await mgr.startScreenShare(videoSenders, () => {
    reverted = true;
  });
  assert.equal(mgr.isScreenSharing, true);
  assert.equal(videoSenders[0].track, screen1);
  assert.equal(videoSenders[1].track, screen1);

  // Browser "Stop sharing" button fires track ended event
  screen1.dispatchEnded();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(reverted, true);
  assert.equal(mgr.isScreenSharing, false);
  assert.equal(videoSenders[0].track, cam1);
  assert.equal(videoSenders[1].track, cam1);
});
