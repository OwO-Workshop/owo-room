// SDP H.264 preference helper for Apple VideoToolbox hardware encode/decode.
// Preserves associated rtx (apt=<pt>) payload types and all fmtp/rtcp-fb lines.

export function preferH264(sdp) {
  if (typeof sdp !== 'string' || sdp.length === 0) {
    return sdp;
  }

  const eol = sdp.includes('\r\n') ? '\r\n' : '\n';
  const lines = sdp.split(eol);

  // Split into session header + per-media sections without mutating non-video sections.
  const sections = [];
  let current = [];
  for (const line of lines) {
    if (line.startsWith('m=')) {
      sections.push(current);
      current = [line];
    } else {
      current.push(line);
    }
  }
  sections.push(current);

  const rewritten = sections.map((section) => {
    if (section.length === 0 || !section[0].startsWith('m=video ')) {
      return section;
    }
    return reorderVideoSection(section);
  });

  return rewritten.flat().join(eol);
}

function reorderVideoSection(section) {
  const mParts = section[0].split(' ');
  if (mParts.length <= 4) {
    return section;
  }

  const header = mParts.slice(0, 3);
  const payloads = mParts.slice(3);

  const h264Pts = [];
  const rtxByApt = new Map();

  for (let i = 1; i < section.length; i += 1) {
    const line = section[i];
    const rtpmap = /^a=rtpmap:(\d+)\s+([^/\s]+)/i.exec(line);
    if (rtpmap && rtpmap[2].toUpperCase() === 'H264') {
      h264Pts.push(rtpmap[1]);
      continue;
    }
    const fmtp = /^a=fmtp:(\d+)\s+(.+)$/i.exec(line);
    if (fmtp) {
      const aptMatch = /(?:^|[;\s])apt=(\d+)(?:$|[;\s])/i.exec(fmtp[2]);
      if (aptMatch) {
        const apt = aptMatch[1];
        const list = rtxByApt.get(apt) || [];
        list.push(fmtp[1]);
        rtxByApt.set(apt, list);
      }
    }
  }

  if (h264Pts.length === 0) {
    return section;
  }

  const payloadSet = new Set(payloads);
  const prioritized = [];
  const seen = new Set();

  for (const pt of h264Pts) {
    if (payloadSet.has(pt) && !seen.has(pt)) {
      prioritized.push(pt);
      seen.add(pt);
      const rtxList = rtxByApt.get(pt) || [];
      for (const rtxPt of rtxList) {
        if (payloadSet.has(rtxPt) && !seen.has(rtxPt)) {
          prioritized.push(rtxPt);
          seen.add(rtxPt);
        }
      }
    }
  }

  if (prioritized.length === 0) {
    return section;
  }

  const remaining = payloads.filter((pt) => !seen.has(pt));
  const nextSection = [...section];
  nextSection[0] = [...header, ...prioritized, ...remaining].join(' ');
  return nextSection;
}
