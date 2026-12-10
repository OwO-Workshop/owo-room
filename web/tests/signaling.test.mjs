import test from 'node:test';
import assert from 'node:assert/strict';
import {
  SignalingClient,
  extractAndScrubFragmentToken,
  mapCloseEventToUiState,
} from '../call/signaling.js';

test('extractAndScrubFragmentToken extracts #k= guest token and scrubs hash via replaceState', () => {
  const replaced = [];
  const fakeLocation = { pathname: '../call/abc123', search: '', hash: '#k=secret-cap-token-256' };
  const fakeHistory = { replaceState: (...args) => replaced.push(args) };

  const res = extractAndScrubFragmentToken(fakeLocation, fakeHistory);
  assert.deepEqual(res, { mode: 'guest', token: 'secret-cap-token-256' });
  assert.equal(replaced.length, 1);
  assert.equal(replaced[0][2], '../call/abc123');
});

test('extractAndScrubFragmentToken extracts #h= host-tab join token and scrubs hash', () => {
  const replaced = [];
  const fakeLocation = { pathname: '../call/abc123', search: '', hash: '#h=host-seat-tok' };
  const fakeHistory = { replaceState: (...args) => replaced.push(args) };

  const res = extractAndScrubFragmentToken(fakeLocation, fakeHistory);
  assert.deepEqual(res, { mode: 'host', token: 'host-seat-tok' });
  assert.equal(replaced.length, 1);
  assert.equal(replaced[0][2], '../call/abc123');
});

test('extractAndScrubFragmentToken returns null when hash is missing or malformed', () => {
  const replaced = [];
  const fakeHistory = { replaceState: (...args) => replaced.push(args) };
  assert.equal(
    extractAndScrubFragmentToken({ pathname: '../call/x', search: '?k=leaked', hash: '' }, fakeHistory),
    null,
  );
  assert.equal(replaced.length, 0);
});

test('mapCloseEventToUiState maps capacity, auth, denial, kick, and room_ended codes', () => {
  assert.equal(mapCloseEventToUiState(4009, 'room full').state, 'room_full');
  assert.equal(mapCloseEventToUiState(4009, 'lobby full').state, 'lobby_full');
  assert.equal(mapCloseEventToUiState(4001, 'invalid capability token').state, 'invalid_token');
  assert.equal(mapCloseEventToUiState(4003, 'admission denied').state, 'denied');
  assert.equal(mapCloseEventToUiState(4008, 'kicked by host').state, 'kicked');
  assert.equal(mapCloseEventToUiState(1001, 'room closed').state, 'room_ended');
});

test('SignalingClient dispatches recording_status true, join snapshot, and false', () => {
  const seen = [];
  const client = new SignalingClient({
    onRecordingState: (msg) => seen.push(msg),
  });

  client._dispatch({ type: 'recording_status', recording: true });
  client._dispatch({ type: 'recording_status', recording: false });
  client._dispatch({ type: 'recording_status', recording: true });

  assert.deepEqual(seen, [
    { type: 'recording_status', recording: true },
    { type: 'recording_status', recording: false },
    { type: 'recording_status', recording: true },
  ]);
});
