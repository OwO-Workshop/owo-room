// Local media capture, mute toggles, live device switching (replaceTrack),
// and getDisplayMedia screen sharing with automatic camera revert on track end.

export const DEFAULT_AUDIO_CONSTRAINTS = Object.freeze({
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
});

export class MediaManager {
  constructor(options = {}) {
    this.mediaDevices =
      options.mediaDevices ||
      (typeof navigator !== 'undefined' ? navigator.mediaDevices : null);
    this.localStream = null;
    this.audioTrack = null;
    this.cameraTrack = null;
    this.screenTrack = null;
    this.audioMuted = true;
    this.videoMuted = true;
    this.isScreenSharing = false;
    this._startingScreenShare = false;
    this._screenEndedHandler = null;
  }

  async startLocalMedia(options = {}) {
    if (!this.mediaDevices || typeof this.mediaDevices.getUserMedia !== 'function') {
      throw new Error('Browser media capture is unavailable.');
    }

    const wantAudio = options.audio !== false;
    const wantVideo = options.video !== false;

    const audioConstraint = wantAudio
      ? {
          ...DEFAULT_AUDIO_CONSTRAINTS,
          ...(options.audioDeviceId ? { deviceId: { exact: options.audioDeviceId } } : {}),
        }
      : false;

    const videoConstraint = wantVideo
      ? options.videoDeviceId
        ? { deviceId: { exact: options.videoDeviceId } }
        : true
      : false;

    const stream = await this.mediaDevices.getUserMedia({
      audio: audioConstraint,
      video: videoConstraint,
    });

    this.stopAll();
    this.localStream = stream;
    this.audioTrack = stream.getAudioTracks()[0] || null;
    this.cameraTrack = stream.getVideoTracks()[0] || null;
    this.audioMuted = options.startAudioMuted !== false;
    this.videoMuted = options.startVideoMuted !== false;
    if (this.audioTrack) {
      this.audioTrack.enabled = !this.audioMuted;
    }
    if (this.cameraTrack) {
      this.cameraTrack.enabled = !this.videoMuted;
    }
    this.isScreenSharing = false;
    return stream;
  }

  toggleAudioMute() {
    this.audioMuted = !this.audioMuted;
    if (this.audioTrack) {
      this.audioTrack.enabled = !this.audioMuted;
    }
    return { audioMuted: this.audioMuted };
  }

  toggleVideoMute() {
    this.videoMuted = !this.videoMuted;
    if (this.cameraTrack) {
      this.cameraTrack.enabled = !this.videoMuted;
    }
    return { videoMuted: this.videoMuted };
  }

  async listDevices() {
    if (!this.mediaDevices || typeof this.mediaDevices.enumerateDevices !== 'function') {
      return { audioInputs: [], videoInputs: [] };
    }
    const devices = await this.mediaDevices.enumerateDevices();
    return {
      audioInputs: devices.filter((d) => d.kind === 'audioinput'),
      videoInputs: devices.filter((d) => d.kind === 'videoinput'),
    };
  }

  async switchAudioDevice(deviceId, senders = []) {
    if (!this.mediaDevices || typeof this.mediaDevices.getUserMedia !== 'function') {
      throw new Error('Browser media capture is unavailable.');
    }

    const nextStream = await this.mediaDevices.getUserMedia({
      audio: {
        ...DEFAULT_AUDIO_CONSTRAINTS,
        deviceId: { exact: deviceId },
      },
      video: false,
    });
    const nextTrack = nextStream.getAudioTracks()[0];
    if (!nextTrack) {
      throw new Error('Selected audio device returned no audio track.');
    }

    nextTrack.enabled = !this.audioMuted;
    try {
      await replaceTrackOnSenders(senders, nextTrack);
    } catch (err) {
      nextTrack.stop();
      throw err;
    }

    const prevTrack = this.audioTrack;
    if (this.localStream) {
      if (prevTrack) {
        this.localStream.removeTrack(prevTrack);
      }
      this.localStream.addTrack(nextTrack);
    } else {
      this.localStream = nextStream;
    }
    this.audioTrack = nextTrack;
    if (prevTrack) {
      prevTrack.stop();
    }
    return nextTrack;
  }

  async switchVideoDevice(deviceId, senders = []) {
    if (!this.mediaDevices || typeof this.mediaDevices.getUserMedia !== 'function') {
      throw new Error('Browser media capture is unavailable.');
    }

    const nextStream = await this.mediaDevices.getUserMedia({
      audio: false,
      video: { deviceId: { exact: deviceId } },
    });
    const nextTrack = nextStream.getVideoTracks()[0];
    if (!nextTrack) {
      throw new Error('Selected video device returned no video track.');
    }

    nextTrack.enabled = !this.videoMuted;
    const prevCamera = this.cameraTrack;

    if (!this.isScreenSharing) {
      try {
        await replaceTrackOnSenders(senders, nextTrack);
      } catch (err) {
        nextTrack.stop();
        throw err;
      }
      if (this.localStream) {
        if (prevCamera) {
          this.localStream.removeTrack(prevCamera);
        }
        this.localStream.addTrack(nextTrack);
      } else {
        this.localStream = nextStream;
      }
    }

    this.cameraTrack = nextTrack;
    if (prevCamera) {
      prevCamera.stop();
    }
    return nextTrack;
  }

  async startScreenShare(sendersOrGetter, onAutoRevert) {
    if (this._startingScreenShare || this.isScreenSharing) {
      return this.screenTrack;
    }
    if (!this.mediaDevices || typeof this.mediaDevices.getDisplayMedia !== 'function') {
      throw new Error('Screen sharing is unavailable in this browser.');
    }

    this._startingScreenShare = true;
    try {
      const displayStream = await this.mediaDevices.getDisplayMedia({
        video: true,
        audio: false,
      });
      const screenTrack = displayStream.getVideoTracks()[0];
      if (!screenTrack) {
        throw new Error('Screen share returned no video track.');
      }

      const senders = resolveSenders(sendersOrGetter);
      await replaceTrackOnSenders(senders, screenTrack);

      if (this.localStream) {
        if (this.cameraTrack) {
          this.localStream.removeTrack(this.cameraTrack);
        }
        this.localStream.addTrack(screenTrack);
      } else {
        this.localStream = displayStream;
      }

      this.screenTrack = screenTrack;
      this.isScreenSharing = true;

      const onEnded = () => {
        void this.stopScreenShare(sendersOrGetter).finally(() => {
          if (typeof onAutoRevert === 'function') {
            onAutoRevert();
          }
        });
      };
      this._screenEndedHandler = onEnded;
      screenTrack.addEventListener('ended', onEnded);
      return screenTrack;
    } finally {
      this._startingScreenShare = false;
    }
  }

  async stopScreenShare(sendersOrGetter = []) {
    if (!this.isScreenSharing && !this.screenTrack) {
      return;
    }

    const activeScreenTrack = this.screenTrack;
    this.isScreenSharing = false;
    this.screenTrack = null;

    if (activeScreenTrack) {
      if (this._screenEndedHandler && typeof activeScreenTrack.removeEventListener === 'function') {
        activeScreenTrack.removeEventListener('ended', this._screenEndedHandler);
      }
      this._screenEndedHandler = null;
      if (this.localStream) {
        this.localStream.removeTrack(activeScreenTrack);
      }
      activeScreenTrack.stop();
    }

    if (this.localStream && this.cameraTrack) {
      this.localStream.addTrack(this.cameraTrack);
    }

    const senders = resolveSenders(sendersOrGetter);
    await replaceTrackOnSenders(senders, this.cameraTrack || null);
  }

  stopAll() {
    if (this.screenTrack) {
      if (this._screenEndedHandler && typeof this.screenTrack.removeEventListener === 'function') {
        this.screenTrack.removeEventListener('ended', this._screenEndedHandler);
      }
      this.screenTrack.stop();
    }
    if (this.localStream) {
      for (const track of this.localStream.getTracks()) {
        track.stop();
      }
    }
    if (this.cameraTrack) {
      this.cameraTrack.stop();
    }
    if (this.audioTrack) {
      this.audioTrack.stop();
    }
    this.localStream = null;
    this.audioTrack = null;
    this.cameraTrack = null;
    this.screenTrack = null;
    this.isScreenSharing = false;
    this._startingScreenShare = false;
    this._screenEndedHandler = null;
  }
}

function resolveSenders(sendersOrGetter) {
  return typeof sendersOrGetter === 'function' ? sendersOrGetter() : sendersOrGetter || [];
}

async function replaceTrackOnSenders(senders, nextTrack) {
  const tasks = [];
  for (const sender of senders) {
    if (sender && typeof sender.replaceTrack === 'function') {
      tasks.push(sender.replaceTrack(nextTrack));
    }
  }
  await Promise.allSettled(tasks);
}
