// Minimal user-mode network backend for the wasm32 Linux console.
//
// It does the same job as rbrix's `UserNet` for the one thing the browser
// oc.sh session needs: ARP/ICMP replies and a guest-initiated TCP proxy whose
// host side is browser/Node `fetch` instead of a host TCP socket. Guest HTTP
// requests are reassembled, fetched asynchronously, and returned as a normal
// HTTP/1.1 response with `Connection: close`.

const GUEST_MAC = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const HOST_MAC = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
const HOST_IP = [10, 0, 2, 2];
const HOST_IP2 = [10, 0, 2, 3];

const ETH_HEADER_LEN = 14;
const ETHERTYPE_IPV4 = 0x0800;
const ETHERTYPE_ARP = 0x0806;
const IPV4_MIN_HEADER_LEN = 20;
const TCP_MIN_HEADER_LEN = 20;
const TCP_MAX_PAYLOAD = 1460;
const ADVERTISED_WINDOW = 65535;
const RETRANSMIT_MS = 400;
const TIME_WAIT_MS = 1500;

const TCP_FIN = 0x01;
const TCP_SYN = 0x02;
const TCP_RST = 0x04;
const TCP_PSH = 0x08;
const TCP_ACK = 0x10;
const MSS_OPTION = Uint8Array.of(2, 4, 0x05, 0xb4);

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: false });

function be16(b, off) {
  return (b[off] << 8) | b[off + 1];
}

function be32(b, off) {
  return ((b[off] << 24) | (b[off + 1] << 16) | (b[off + 2] << 8) | b[off + 3]) >>> 0;
}

function write16(b, off, value) {
  b[off] = (value >>> 8) & 0xff;
  b[off + 1] = value & 0xff;
}

function write32(b, off, value) {
  b[off] = (value >>> 24) & 0xff;
  b[off + 1] = (value >>> 16) & 0xff;
  b[off + 2] = (value >>> 8) & 0xff;
  b[off + 3] = value & 0xff;
}

function seqLe(a, b) {
  return ((a - b) | 0) <= 0;
}

function seqDiff(a, b) {
  return (a - b) | 0;
}

function rawSum(data) {
  let sum = 0;
  let i = 0;
  for (; i + 1 < data.length; i += 2) {
    sum = (sum + ((data[i] << 8) | data[i + 1])) >>> 0;
  }
  if (i < data.length) sum = (sum + (data[i] << 8)) >>> 0;
  return sum;
}

function foldSum(sum) {
  while (sum >>> 16) sum = ((sum & 0xffff) + (sum >>> 16)) >>> 0;
  return (~sum) & 0xffff;
}

function checksum(data) {
  return foldSum(rawSum(data));
}

function transportChecksum(srcIp, dstIp, proto, seg) {
  let sum = 0;
  sum = (sum + rawSum(srcIp)) >>> 0;
  sum = (sum + rawSum(dstIp)) >>> 0;
  sum = (sum + proto) >>> 0;
  sum = (sum + seg.length) >>> 0;
  sum = (sum + rawSum(seg)) >>> 0;
  return foldSum(sum);
}

function isVirtualIp(ip) {
  return (
    (ip[0] === HOST_IP[0] && ip[1] === HOST_IP[1] && ip[2] === HOST_IP[2] && ip[3] === HOST_IP[3]) ||
    (ip[0] === HOST_IP2[0] &&
      ip[1] === HOST_IP2[1] &&
      ip[2] === HOST_IP2[2] &&
      ip[3] === HOST_IP2[3])
  );
}

function parseMss(options) {
  let i = 0;
  while (i < options.length) {
    const kind = options[i];
    if (kind === 0) break;
    if (kind === 1) {
      i += 1;
      continue;
    }
    if (i + 1 >= options.length) break;
    const len = options[i + 1];
    if (len < 2 || i + len > options.length) break;
    if (kind === 2 && len === 4) {
      const mss = be16(options, i + 2);
      if (mss >= 64) return Math.min(mss, TCP_MAX_PAYLOAD);
    }
    i += len;
  }
  return TCP_MAX_PAYLOAD;
}

function concatBytes(chunks, total) {
  if (chunks.length === 1) return chunks[0];
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

function parseHttpRequest(bytes) {
  const marker = [13, 10, 13, 10];
  let headEnd = -1;
  for (let i = 0; i + 4 <= bytes.length; i += 1) {
    if (
      bytes[i] === marker[0] &&
      bytes[i + 1] === marker[1] &&
      bytes[i + 2] === marker[2] &&
      bytes[i + 3] === marker[3]
    ) {
      headEnd = i;
      break;
    }
  }
  if (headEnd < 0) return null;
  const head = decoder.decode(bytes.subarray(0, headEnd));
  const lines = head.split("\r\n");
  const requestLine = lines.shift() || "";
  const parts = requestLine.split(" ");
  if (parts.length < 3) return null;
  const [method, path] = parts;
  const headers = {};
  for (const line of lines) {
    const colon = line.indexOf(":");
    if (colon <= 0) continue;
    const name = line.slice(0, colon).trim().toLowerCase();
    const value = line.slice(colon + 1).trim();
    headers[name] = headers[name] ? `${headers[name]}, ${value}` : value;
  }
  const contentLength = Number.parseInt(headers["content-length"] || "0", 10) || 0;
  if (headers["transfer-encoding"]?.toLowerCase().includes("chunked")) {
    // BusyBox wget's --post-file uses Content-Length; chunked request bodies
    // are not needed for the relay client.
    return null;
  }
  const bodyStart = headEnd + 4;
  if (bytes.length < bodyStart + contentLength) return null;
  return {
    method,
    path,
    headers,
    body: bytes.subarray(bodyStart, bodyStart + contentLength),
    headEnd: bodyStart + contentLength,
  };
}

export class UserNet {
  constructor({ baseUrl = "", fetchImpl = globalThis.fetch?.bind(globalThis), onActivity = null } = {}) {
    this.baseUrl = baseUrl;
    this.fetchImpl = fetchImpl;
    this.onActivity = onActivity;
    this.rxQueue = [];
    this.conns = new Map();
    this.pendingFetches = 0;
    this.nextIsn = 0x20000000;
    this.ipId = 1;
  }

  handleTxFrame(frame) {
    if (!frame || frame.length < ETH_HEADER_LEN) return;
    const dstMac = frame.subarray(0, 6);
    let broadcast = true;
    for (let i = 0; i < 6; i += 1) {
      if (dstMac[i] !== 0xff) {
        broadcast = false;
        break;
      }
    }
    let toHost = broadcast;
    if (!toHost) {
      toHost = true;
      for (let i = 0; i < 6; i += 1) {
        if (dstMac[i] !== HOST_MAC[i]) {
          toHost = false;
          break;
        }
      }
    }
    if (!toHost) return;
    const ethertype = be16(frame, 12);
    if (ethertype === ETHERTYPE_ARP) this.handleArp(frame);
    else if (ethertype === ETHERTYPE_IPV4) this.handleIpv4(frame);
  }

  poll() {
    const now = performance.now();
    for (const [key, conn] of [...this.conns.entries()]) {
      if (conn.state === "syn") {
        if (now - conn.lastTx >= RETRANSMIT_MS) {
          this.emitTcp(conn, conn.iss, conn.rcvNxt, TCP_SYN | TCP_ACK, ADVERTISED_WINDOW, MSS_OPTION, null);
          conn.lastTx = now;
        }
        continue;
      }
      if (conn.state === "timewait") {
        if (now >= conn.timeWaitUntil) this.conns.delete(key);
        continue;
      }
      if (conn.state !== "established") continue;

      if (conn.outBytes && conn.outOffset < conn.outBytes.length) {
        const inflight = (conn.sndNxt - conn.sndUna) >>> 0;
        let room = Math.max(0, conn.guestWnd - inflight);
        const mss = Math.max(64, conn.guestMss) || TCP_MAX_PAYLOAD;
        while (room > 0 && conn.outOffset < conn.outBytes.length) {
          const n = Math.min(mss, conn.outBytes.length - conn.outOffset, room);
          const payload = conn.outBytes.subarray(conn.outOffset, conn.outOffset + n);
          const seq = conn.sndNxt;
          this.emitTcp(conn, seq, conn.rcvNxt, TCP_ACK | TCP_PSH, ADVERTISED_WINDOW, null, payload);
          conn.unacked.push({ seq, data: payload });
          conn.sndNxt = (conn.sndNxt + n) >>> 0;
          conn.outOffset += n;
          conn.lastTx = now;
          room -= n;
        }
      }

      if (
        conn.outBytes &&
        conn.outOffset >= conn.outBytes.length &&
        !conn.ourFinSent &&
        conn.sndUna === conn.sndNxt
      ) {
        this.emitTcp(conn, conn.sndNxt, conn.rcvNxt, TCP_FIN | TCP_ACK, ADVERTISED_WINDOW, null, null);
        conn.sndNxt = (conn.sndNxt + 1) >>> 0;
        conn.ourFinSent = true;
        conn.lastTx = now;
      }

      if (conn.unacked.length && now - conn.lastTx >= RETRANSMIT_MS) {
        const first = conn.unacked[0];
        this.emitTcp(
          conn,
          first.seq,
          conn.rcvNxt,
          TCP_ACK | TCP_PSH,
          ADVERTISED_WINDOW,
          null,
          first.data,
        );
        conn.lastTx = now;
      } else if (conn.ourFinSent && conn.sndUna !== conn.sndNxt && now - conn.lastTx >= RETRANSMIT_MS) {
        this.emitTcp(conn, conn.sndUna, conn.rcvNxt, TCP_FIN | TCP_ACK, ADVERTISED_WINDOW, null, null);
        conn.lastTx = now;
      }

      if (conn.guestFin && conn.ourFinSent && conn.ourFinAcked) {
        conn.state = "timewait";
        conn.timeWaitUntil = now + TIME_WAIT_MS;
        conn.unacked = [];
      }
    }
    const frames = this.rxQueue;
    this.rxQueue = [];
    return frames;
  }

  needsAttention() {
    if (this.rxQueue.length > 0) return true;
    for (const conn of this.conns.values()) {
      if (conn.state === "syn") return true;
      if (conn.outBytes && conn.outOffset < conn.outBytes.length) return true;
      if (conn.unacked.length > 0) return true;
      if (conn.ourFinSent && !conn.ourFinAcked) return true;
    }
    return false;
  }

  waitingOnFetch() {
    return this.pendingFetches > 0;
  }

  isVirtualIp(ip) {
    return isVirtualIp(ip);
  }

  handleArp(frame) {
    const arp = frame.subarray(ETH_HEADER_LEN);
    if (arp.length < 28) return;
    if (be16(arp, 0) !== 1 || be16(arp, 2) !== ETHERTYPE_IPV4) return;
    if (arp[4] !== 6 || arp[5] !== 4) return;
    if (be16(arp, 6) !== 1) return;
    const sha = arp.subarray(8, 14);
    const spa = arp.subarray(14, 18);
    const tpa = arp.subarray(24, 28);
    if (!isVirtualIp(tpa)) return;
    if (sha.every((b) => b === 0)) return;
    const out = new Uint8Array(ETH_HEADER_LEN + 28);
    out.set(sha, 0);
    out.set(HOST_MAC, 6);
    write16(out, 12, ETHERTYPE_ARP);
    const a = 14;
    write16(out, a, 1);
    write16(out, a + 2, ETHERTYPE_IPV4);
    out[a + 4] = 6;
    out[a + 5] = 4;
    write16(out, a + 6, 2);
    out.set(HOST_MAC, a + 8);
    out.set(tpa, a + 14);
    out.set(sha, a + 18);
    out.set(spa, a + 24);
    this.rxQueue.push(out);
  }

  handleIpv4(frame) {
    const ip = frame.subarray(ETH_HEADER_LEN);
    if (ip.length < IPV4_MIN_HEADER_LEN) return;
    if (ip[0] >>> 4 !== 4) return;
    const ihl = (ip[0] & 0x0f) * 4;
    if (ihl < IPV4_MIN_HEADER_LEN || ihl > ip.length) return;
    const totalLen = be16(ip, 2);
    if (totalLen < ihl || totalLen > ip.length) return;
    if (checksum(ip.subarray(0, ihl)) !== 0) return;
    if (be16(ip, 6) & 0x3fff) return;
    const srcIp = Array.from(ip.subarray(12, 16));
    const dstIp = Array.from(ip.subarray(16, 20));
    if (!isVirtualIp(dstIp)) return;
    const proto = ip[9];
    const payload = ip.subarray(ihl, totalLen);
    if (proto === 1) this.handleIcmp(srcIp, dstIp, payload);
    else if (proto === 6) this.handleTcp(srcIp, dstIp, payload);
  }

  handleIcmp(srcIp, dstIp, icmp) {
    if (icmp.length < 8 || icmp[0] !== 8 || icmp[1] !== 0) return;
    if (checksum(icmp) !== 0) return;
    const reply = new Uint8Array(icmp);
    reply[0] = 0;
    reply[1] = 0;
    reply[2] = 0;
    reply[3] = 0;
    write16(reply, 2, checksum(reply));
    this.emitIpv4(srcIp, dstIp, 1, reply);
  }

  handleTcp(srcIp, dstIp, seg) {
    if (seg.length < TCP_MIN_HEADER_LEN) return;
    const doff = (seg[12] >>> 4) * 4;
    if (doff < TCP_MIN_HEADER_LEN || doff > seg.length) return;
    if (transportChecksum(srcIp, dstIp, 6, seg) !== 0) return;
    const srcPort = be16(seg, 0);
    const dstPort = be16(seg, 2);
    const seq = be32(seg, 4);
    const ackNum = be32(seg, 8);
    const flags = seg[13];
    const window = be16(seg, 14);
    const options = seg.subarray(TCP_MIN_HEADER_LEN, doff);
    const payload = seg.subarray(doff);
    const key = `${srcIp.join(".")}:${srcPort}->${dstIp.join(".")}:${dstPort}`;
    if (!isVirtualIp(dstIp)) return;
    if (flags & TCP_RST) {
      this.conns.delete(key);
      return;
    }

    if (flags & TCP_SYN && !(flags & TCP_ACK)) {
      const existing = this.conns.get(key);
      if (existing && existing.state === "syn" && existing.irs === seq) {
        this.emitTcp(existing, existing.iss, existing.rcvNxt, TCP_SYN | TCP_ACK, ADVERTISED_WINDOW, MSS_OPTION, null);
        existing.lastTx = performance.now();
        return;
      }
      if (existing && existing.state === "established") return;
      this.conns.delete(key);
      const iss = this.nextIsn >>> 0;
      this.nextIsn = (this.nextIsn + 0x00010000) >>> 0;
      const rcvNxt = (seq + 1) >>> 0;
      const conn = {
        key,
        state: "syn",
        srcIp,
        guestPort: srcPort,
        dstIp,
        dstPort,
        irs: seq,
        iss,
        sndUna: iss,
        sndNxt: (iss + 1) >>> 0,
        rcvNxt,
        guestWnd: window,
        guestMss: parseMss(options),
        unacked: [],
        rxChunks: [],
        rxBytes: 0,
        ooo: [],
        requestDone: false,
        fetchStarted: false,
        outBytes: null,
        outOffset: 0,
        guestFin: false,
        ourFinSent: false,
        ourFinAcked: false,
        lastTx: performance.now(),
        timeWaitUntil: 0,
      };
      this.conns.set(key, conn);
      this.emitTcp(conn, iss, rcvNxt, TCP_SYN | TCP_ACK, ADVERTISED_WINDOW, MSS_OPTION, null);
      return;
    }

    const conn = this.conns.get(key);
    if (!conn) {
      if (flags & TCP_ACK) {
        const reply = {
          srcIp,
          guestPort: srcPort,
          dstIp,
          dstPort,
        };
        this.emitTcp(reply, 0, ackNum, TCP_RST, 0, null, null);
      } else {
        let segLen = payload.length;
        if (flags & TCP_SYN) segLen += 1;
        if (flags & TCP_FIN) segLen += 1;
        const reply = { srcIp, guestPort: srcPort, dstIp, dstPort };
        this.emitTcp(reply, 0, (seq + segLen) >>> 0, TCP_RST | TCP_ACK, 0, null, null);
      }
      return;
    }

    const now = performance.now();
    if (conn.state === "timewait") {
      if (flags & TCP_FIN) {
        this.emitTcp(conn, conn.sndNxt, conn.rcvNxt, TCP_ACK, ADVERTISED_WINDOW, null, null);
      }
      return;
    }

    if (conn.state === "syn") {
      if (!(flags & TCP_ACK) || ackNum !== conn.sndNxt) return;
      conn.state = "established";
      conn.sndUna = ackNum;
      conn.guestWnd = window;
      conn.lastTx = now;
    } else if (flags & TCP_ACK) {
      conn.guestWnd = window;
      const inRange = seqLe(conn.sndUna, ackNum) && seqLe(ackNum, conn.sndNxt);
      if (inRange && ackNum !== conn.sndUna) {
        let acked = (ackNum - conn.sndUna) >>> 0;
        while (conn.unacked.length && acked > 0) {
          const seg = conn.unacked[0];
          if (acked >= seg.data.length) {
            acked -= seg.data.length;
            conn.unacked.shift();
          } else {
            // Partial ACK: trim the unacked segment prefix.
            seg.seq = (seg.seq + acked) >>> 0;
            seg.data = seg.data.subarray(acked);
            acked = 0;
          }
        }
        conn.sndUna = ackNum;
        conn.lastTx = now;
        if (conn.sndUna === conn.sndNxt && conn.ourFinSent) conn.ourFinAcked = true;
      }
    }

    let needAck = false;
    if (payload.length && !conn.guestFin && conn.state === "established") {
      this.acceptData(conn, seq, payload);
      needAck = true;
      if (!conn.fetchStarted && !conn.requestDone) {
        const bytes = concatBytes(conn.rxChunks, conn.rxBytes);
        const req = parseHttpRequest(bytes);
        if (req) {
          conn.requestDone = true;
          // Keep only bytes after this request; one request per connection.
          conn.rxChunks = [];
          conn.rxBytes = 0;
          this.startFetch(conn, req);
        }
      }
    }

    if (flags & TCP_FIN && !conn.guestFin && conn.state === "established") {
      const finSeq = (seq + payload.length) >>> 0;
      if (finSeq === conn.rcvNxt) {
        conn.rcvNxt = (conn.rcvNxt + 1) >>> 0;
        conn.guestFin = true;
        needAck = true;
      }
    }
    if (needAck) {
      this.emitTcp(conn, conn.sndNxt, conn.rcvNxt, TCP_ACK, ADVERTISED_WINDOW, null, null);
    }
  }

  acceptData(conn, seq, data) {
    if (!data.length) return;
    const diff = seqDiff(seq, conn.rcvNxt);
    if (diff > 0) {
      if (
        conn.ooo.length < 32 &&
        conn.rxBytes + data.length <= 256 * 1024 &&
        !conn.ooo.some((item) => item.seq === seq)
      ) {
        conn.ooo.push({ seq, data: new Uint8Array(data) });
      }
      return;
    }
    const endRel = diff + data.length;
    if (endRel <= 0) return;
    const skip = -diff;
    this.appendRx(conn, data.subarray(skip));
    this.drainOoo(conn);
  }

  appendRx(conn, data) {
    if (!data.length) return;
    const copy = new Uint8Array(data);
    conn.rxChunks.push(copy);
    conn.rxBytes += copy.length;
    conn.rcvNxt = (conn.rcvNxt + copy.length) >>> 0;
  }

  drainOoo(conn) {
    for (;;) {
      let found = -1;
      for (let i = 0; i < conn.ooo.length; i += 1) {
        const item = conn.ooo[i];
        const diff = seqDiff(item.seq, conn.rcvNxt);
        if (diff <= 0 && diff + item.data.length > 0) {
          found = i;
          break;
        }
      }
      if (found < 0) break;
      const [item] = conn.ooo.splice(found, 1);
      const diff = seqDiff(item.seq, conn.rcvNxt);
      const skip = Math.max(0, -diff);
      if (skip < item.data.length) this.appendRx(conn, item.data.subarray(skip));
    }
  }

  async startFetch(conn, req) {
    conn.fetchStarted = true;
    this.pendingFetches += 1;
    let statusLine = "HTTP/1.1 200 OK";
    let contentType = "application/octet-stream";
    let body = new Uint8Array(0);
    try {
      if (typeof this.fetchImpl !== "function") throw new Error("fetch unavailable");
      let target = req.path;
      if (/^https?:\/\//i.test(target)) {
        // A guest using proxy-style absolute-form requests still targets the
        // virtual gateway; route its path through the same-origin relay proxy
        // instead of asking the browser to fetch 10.0.2.2 directly.
        const parsed = new URL(target);
        const host = (parsed.hostname || "").split(".").map(Number);
        if (host.length === 4 && isVirtualIp(host)) target = parsed.pathname + parsed.search;
      }
      const url = new URL(target, this.baseUrl || undefined).toString();
      const headers = {};
      const skip = new Set(["host", "connection", "content-length", "transfer-encoding", "user-agent", "accept-encoding"]);
      for (const [name, value] of Object.entries(req.headers)) {
        if (!skip.has(name)) headers[name] = value;
      }
      const method = req.method.toUpperCase();
      const options = { method, headers };
      if (method !== "GET" && method !== "HEAD") options.body = req.body;
      const resp = await this.fetchImpl(url, options);
      const bytes = new Uint8Array(await resp.arrayBuffer());
      statusLine = `HTTP/1.1 ${resp.status} ${resp.statusText || "OK"}`;
      contentType = resp.headers.get("content-type") || "application/octet-stream";
      body = bytes;
    } catch (error) {
      statusLine = "HTTP/1.1 502 Bad Gateway";
      contentType = "text/plain; charset=utf-8";
      body = encoder.encode(`relay fetch failed: ${error?.message || error}\n`);
    }
    const head = encoder.encode(
      `${statusLine}\r\nContent-Type: ${contentType}\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n`,
    );
    const out = new Uint8Array(head.length + body.length);
    out.set(head, 0);
    out.set(body, head.length);
    conn.outBytes = out;
    conn.outOffset = 0;
    this.pendingFetches = Math.max(0, this.pendingFetches - 1);
    this.onActivity?.();
  }

  // Build a host->guest IPv4 frame: `guestIp` is the destination, `hostIp`
  // is the virtual gateway source.
  emitIpv4(guestIp, hostIp, proto, payload) {
    const totalLen = IPV4_MIN_HEADER_LEN + payload.length;
    if (totalLen > 1500 || totalLen > 0xffff) return;
    const frame = new Uint8Array(ETH_HEADER_LEN + totalLen);
    frame.set(GUEST_MAC, 0);
    frame.set(HOST_MAC, 6);
    write16(frame, 12, ETHERTYPE_IPV4);
    const ip = frame.subarray(ETH_HEADER_LEN);
    ip[0] = 0x45;
    ip[1] = 0;
    write16(ip, 2, totalLen);
    write16(ip, 4, this.ipId);
    this.ipId = (this.ipId + 1) & 0xffff;
    write16(ip, 6, 0x4000);
    ip[8] = 64;
    ip[9] = proto;
    ip.set(hostIp, 12);
    ip.set(guestIp, 16);
    write16(ip, 10, checksum(ip.subarray(0, IPV4_MIN_HEADER_LEN)));
    ip.set(payload, IPV4_MIN_HEADER_LEN);
    this.rxQueue.push(frame);
  }

  emitTcp(conn, seq, ack, flags, window, options, payload) {
    const opt = options || new Uint8Array(0);
    const data = payload || new Uint8Array(0);
    const headerLen = TCP_MIN_HEADER_LEN + opt.length;
    const total = headerLen + data.length;
    if (total > 1500 - IPV4_MIN_HEADER_LEN) return;
    const seg = new Uint8Array(total);
    write16(seg, 0, conn.dstPort);
    write16(seg, 2, conn.guestPort);
    write32(seg, 4, seq >>> 0);
    write32(seg, 8, ack >>> 0);
    seg[12] = (headerLen / 4) << 4;
    seg[13] = flags;
    write16(seg, 14, window);
    seg.set(opt, TCP_MIN_HEADER_LEN);
    seg.set(data, headerLen);
    write16(seg, 16, transportChecksum(conn.dstIp, conn.srcIp, 6, seg));
    this.emitIpv4(conn.srcIp, conn.dstIp, 6, seg);
  }
}
