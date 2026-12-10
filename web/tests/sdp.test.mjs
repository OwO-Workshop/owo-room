import test from 'node:test';
import assert from 'node:assert/strict';
import { preferH264 } from '../call/sdp.js';

const CHROME_OFFER = [
  'v=0',
  'o=- 12345 2 IN IP4 127.0.0.1',
  's=-',
  't=0 0',
  'm=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8',
  'c=IN IP4 0.0.0.0',
  'a=rtpmap:111 opus/48000/2',
  'a=fmtp:111 minptime=10;useinbandfec=1',
  'm=video 9 UDP/TLS/RTP/SAVPF 96 97 98 99 102 103 104 105',
  'c=IN IP4 0.0.0.0',
  'a=rtpmap:96 VP8/90000',
  'a=rtpmap:97 rtx/90000',
  'a=fmtp:97 apt=96',
  'a=rtpmap:98 VP9/90000',
  'a=rtpmap:99 rtx/90000',
  'a=fmtp:99 apt=98',
  'a=rtpmap:102 H264/90000',
  'a=rtcp-fb:102 goog-remb',
  'a=rtcp-fb:102 nack',
  'a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f',
  'a=rtpmap:103 rtx/90000',
  'a=fmtp:103 apt=102',
  'a=rtpmap:104 H264/90000',
  'a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=64001f',
  'a=rtpmap:105 rtx/90000',
  'a=fmtp:105 apt=104',
  'm=application 9 UDP/DTLS/SCTP webrtc-datachannel',
  'c=IN IP4 0.0.0.0',
  'a=sctp-port:5000',
  '',
].join('\r\n');

const SAFARI_OFFER = [
  'v=0',
  'o=- 999 2 IN IP4 127.0.0.1',
  's=-',
  't=0 0',
  'm=video 9 UDP/TLS/RTP/SAVPF 100 101 120 121',
  'a=rtpmap:100 VP8/90000',
  'a=rtpmap:101 rtx/90000',
  'a=fmtp:101 apt=100',
  'a=rtpmap:120 h264/90000',
  'a=fmtp:120 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f',
  'a=rtpmap:121 rtx/90000',
  'a=fmtp:121 apt=120;rtx-time=3000',
  '',
].join('\r\n');

const FIREFOX_OFFER = [
  'v=0',
  'o=mozilla...THIS_IS_SDPARTA-99 1 0 IN IP4 0.0.0.0',
  's=-',
  't=0 0',
  'm=audio 9 UDP/TLS/RTP/SAVPF 109 9',
  'a=rtpmap:109 opus/48000/2',
  'm=video 9 UDP/TLS/RTP/SAVPF 120 121 126 97',
  'a=rtpmap:120 VP8/90000',
  'a=rtpmap:121 VP9/90000',
  'a=rtpmap:126 H264/90000',
  'a=fmtp:126 profile-level-id=42e01f;level-asymmetry-allowed=1;packetization-mode=1',
  'a=rtpmap:97 H264/90000',
  'a=fmtp:97 profile-level-id=42e01f;level-asymmetry-allowed=1',
  '',
].join('\n');

test('Chrome offer: promotes H.264 + matching rtx first, leaves audio/data intact', () => {
  const out = preferH264(CHROME_OFFER);
  assert.ok(out.includes('m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8\r\n'));
  assert.ok(out.includes('m=video 9 UDP/TLS/RTP/SAVPF 102 103 104 105 96 97 98 99\r\n'));
  assert.ok(out.includes('a=fmtp:103 apt=102\r\n'));
  assert.ok(out.includes('a=fmtp:105 apt=104\r\n'));
  assert.ok(out.includes('a=rtcp-fb:102 goog-remb\r\n'));
  assert.ok(out.includes('a=rtcp-fb:102 nack\r\n'));
  assert.ok(out.includes('m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n'));
});

test('Safari offer: case-insensitive h264 + rtx with extra fmtp params', () => {
  const out = preferH264(SAFARI_OFFER);
  assert.ok(out.includes('m=video 9 UDP/TLS/RTP/SAVPF 120 121 100 101\r\n'));
  assert.ok(out.includes('a=fmtp:121 apt=120;rtx-time=3000\r\n'));
});

test('Firefox offer: LF line endings preserved and multiple H.264 without rtx promoted', () => {
  const out = preferH264(FIREFOX_OFFER);
  assert.ok(!out.includes('\r\n'));
  assert.ok(out.includes('m=audio 9 UDP/TLS/RTP/SAVPF 109 9\n'));
  assert.ok(out.includes('m=video 9 UDP/TLS/RTP/SAVPF 126 97 120 121\n'));
});

test('Offer without H.264 returns byte-for-byte unchanged', () => {
  const vp8Only = [
    'v=0',
    'm=video 9 UDP/TLS/RTP/SAVPF 96 97',
    'a=rtpmap:96 VP8/90000',
    'a=rtpmap:97 rtx/90000',
    'a=fmtp:97 apt=96',
    '',
  ].join('\r\n');
  assert.equal(preferH264(vp8Only), vp8Only);
});
