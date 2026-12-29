// SPDX-License-Identifier: AGPL-3.0-only
import { encodeOperation, operationReceiver } from './operations.js';

// OVC1: 36-byte big-endian header, SHA-256,
// one independent picture, optional full-frame OVD1.
const HEADER = 36, STREAM = HEADER + 32, MAX_STREAM = 64 * 1024 * 1024;
const codecs = [null, 'avc1.42001f', 'hev1.1.6.L120.B0', 'av01.0.08M.08'];

// One authenticated startup pair. A temporary codec reference may be lossy;
// only the final SHA-256 verified result is eligible for exact continuation.
export function codecStartup({Reconstruction,width,height,epoch,sequence,canView,onFrame,onPreview,tolerance=0,decode}) {
  if(!Number.isInteger(tolerance)||tolerance<0||tolerance>255||typeof onFrame!=='function'||typeof canView!=='function')
    throw TypeError('startup contract');
  let base,hash,closed=false,busy=false;
  function close(){closed=true;base=hash=undefined;decoder.close();}
  function allowed(){return !closed && canView()===true && !closed;}
  const decoder=hybridReceiver({Reconstruction,width,height,canView:allowed,maxError:255,decode,
    onFrame:f=>{base=f.pixels;}});
  async function receive(bytes) {
    if(closed||busy)return false;
    busy=true;
    try {
      if(!allowed()||!(bytes instanceof Uint8Array)||bytes.length<69||bytes.length>width*height*4+65536)throw Error('startup packet');
      const view=new DataView(bytes.buffer,bytes.byteOffset,bytes.length);
      if(!base) {
        if(view.getUint32(0)!==0x4f564331||view.getBigUint64(8)!==epoch||view.getBigUint64(16)!==sequence||view.getUint32(32))throw Error('base binding');
        const maxError=bytes[5];
        hash=new Uint8Array(bytes.subarray(36,68));
        if(!await decoder.receive(bytes)||!allowed()||!base)throw Error('base decode');
        if(tolerance>0 && maxError<=tolerance)onPreview?.({pixels:base.slice(),maxError});
        return !closed;
      }
      if(view.getUint32(0)!==0x4f565a31||!hash.every((b,i)=>b===bytes[4+i]))throw Error('wrong base');
      const target=new Uint8Array(bytes.subarray(36,68));
      const reader=new Blob([bytes.subarray(68)]).stream().pipeThrough(new DecompressionStream('deflate')).getReader();
      const pixels=base.slice();
      let offset=0;
      try {
        for(;;) {
          const {value,done}=await reader.read();
          if(done)break;
          if(!allowed()||value.length>pixels.length-offset)throw Error('excess correction');
          for(const b of value)pixels[offset++]+=b;
        }
      } finally {await reader.cancel();}
      if(offset!==pixels.length)throw Error('short correction');
      const result=new Uint8Array(await crypto.subtle.digest('SHA-256',pixels));
      if(!allowed()||!result.every((b,i)=>b===target[i]))throw Error('invalid reconstruction');
      close();onFrame({epoch,sequence,pixels});return true;
    } catch {close();return false;} finally {busy=false;}
  }
  return {receive,close};
}

async function webDecode({codec, width, height, data, canonical}) {
  // No description: AVC and HEVC carry parameter sets in Annex B.
  let frame, failure;
  const decoder = new VideoDecoder({
    output(value) {
      if (!frame) frame = value;
      else { value.close(); failure = Error('multiple pictures'); }
    },
    error(error) { failure = error; }
  });
  try {
    decoder.configure({codec:codecs[codec], codedWidth:width, codedHeight:height});
    decoder.decode(new EncodedVideoChunk({type:'key', timestamp:0, data}));
    await decoder.flush();
    if (failure) throw failure;
    if (frame?.visibleRect?.width !== width || frame.visibleRect.height !== height)
      throw RangeError('unexpected picture size');
    const pixels = new Uint8Array(width * height * 4);
    if (canonical) {
      if (frame.format!=='I420' || width%2 || height%2) throw Error(`I420 required; got ${frame.format}`);
      const yuv=new Uint8Array(frame.allocationSize());
      const [y,u,v]=await frame.copyTo(yuv);
      const clamp=value=>Math.max(0,Math.min(255,(value+128)>>8));
      for(let j=0;j<height;j++) for(let i=0;i<width;i++) {
        const c=yuv[y.offset+j*y.stride+i]-16;
        const d=yuv[u.offset+(j>>1)*u.stride+(i>>1)]-128;
        const e=yuv[v.offset+(j>>1)*v.stride+(i>>1)]-128;
        const pos=(j*width+i)*4;
        pixels[pos]=clamp(298*c+409*e);
        pixels[pos+1]=clamp(298*c-100*d-208*e);
        pixels[pos+2]=clamp(298*c+516*d);
        pixels[pos+3]=255;
      }
      return pixels;
    }
    await frame.copyTo(pixels, {format:'RGBA', layout:[{offset:0, stride:width * 4}]});
    return pixels;
  } finally {
    frame?.close();
    if (decoder.state !== 'closed') decoder.close();
  }
}

// Await each receive before sending the next message. An injected decoder must
// decode exactly one independent picture and return tightly packed RGBA8.
export function hybridReceiver({Reconstruction, width, height, canView, onFrame,
  onRefresh = () => {}, maxError = 0, decode = webDecode}) {
  if (!Number.isInteger(maxError) || maxError < 0 || maxError > 255)
    throw RangeError('invalid channel tolerance');
  if (![canView, onFrame, decode].every(f => typeof f === 'function'))
    throw TypeError('missing hybrid receiver callback');
  let closed = false, busy = false, epoch, sequence;
  const operations = operationReceiver({Reconstruction, width, height, canView:allowed,
    onRefresh, onPicture(frame) {
      ({epoch, sequence} = frame);
      onFrame(frame);
    }});
  const size = width * height * 4;

  function close() {
    closed = true;
    operations.close();
  }

  function allowed() {
    try { if (!closed && canView() === true && !closed) return true; }
    catch { /* End this grant. */ }
    close();
    return false;
  }

  async function picture(bytes, view) {
    const codec = view.getUint8(4), nextEpoch = view.getBigUint64(8), next = view.getBigUint64(16);
    const length = view.getUint32(28), correction = view.getUint32(32);
    const profile=view.getUint16(6);
    if (!codecs[codec] || view.getUint8(5) > maxError || profile>1 ||
        view.getUint16(24) !== width || view.getUint16(26) !== height ||
        !length || length > MAX_STREAM || STREAM + length + correction !== bytes.length ||
        (correction && (correction < 22 || correction > 20 + 2 * size ||
          view.getUint32(STREAM + length) !== 0x4f564431))) throw RangeError('invalid OVC1');
    if (epoch !== undefined && (nextEpoch < epoch || (nextEpoch === epoch && next <= sequence))) return;

    // Snapshot caller-owned buffers across awaits, including Node Buffer views.
    const expected = new Uint8Array(bytes.subarray(HEADER, STREAM));
    const residual = new Uint8Array(bytes.subarray(STREAM + length));
    const data = new Uint8Array(bytes.subarray(STREAM, STREAM + length));
    const decoded = await decode({codec, width, height, data,...(profile?{canonical:true}:{})});
    if (!allowed()) return;
    if (!(decoded instanceof Uint8Array) || decoded.length !== size) throw RangeError('invalid RGBA');
    let pixels;
    if (correction) {
      // Scratch sequence numbers keep the live reference intact until verification.
      const scratch = new Reconstruction(width, height);
      try {
        scratch.seed(0n, decoded);
        scratch.residual(0n, 1n, 0, 0, width, height, residual);
        pixels = scratch.pixels();
      } finally { scratch.free(); }
    } else pixels = new Uint8Array(decoded);
    const digest = new Uint8Array(await globalThis.crypto.subtle.digest('SHA-256', pixels));
    if (!expected.every((byte, i) => byte === digest[i])) throw Error('picture digest mismatch');
    if (allowed()) return encodeOperation({kind:'seed', epoch:nextEpoch, next, width, height, data:pixels});
  }

  async function receive(bytes) {
    if (closed || busy) return false;
    busy = true;
    try {
      if (bytes instanceof Uint8Array && bytes.length >= 4) {
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
        if (view.getUint32(0) === 0x4f564331) {
          if (!allowed()) return false;
          try { bytes = await picture(bytes, view); }
          catch (error) {
            if (allowed()) onRefresh(error);
            return false;
          }
          if (!bytes) return false;
        }
      }
      return operations.receive(bytes);
    } finally { busy = false; }
  }
  return {receive, close};
}
