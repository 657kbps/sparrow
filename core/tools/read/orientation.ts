// WebP EXIF scanning adapted from pi-coding-agent 0.87.1, utils/exif-orientation.ts.
// See ../PI-LICENSE. JPEG orientation is already parsed by image-size.
function tiffOrientation(bytes: Buffer): number {
  if (bytes.length < 8) return 1;
  const order = bytes.toString('ascii', 0, 2);
  if (order !== 'II' && order !== 'MM') return 1;
  const read16 = (offset: number) =>
    order === 'II' ? bytes.readUInt16LE(offset) : bytes.readUInt16BE(offset);
  const read32 = (offset: number) =>
    order === 'II' ? bytes.readUInt32LE(offset) : bytes.readUInt32BE(offset);
  if (read16(2) !== 42) return 1;
  const start = read32(4);
  if (start + 2 > bytes.length) return 1;
  const count = read16(start);
  for (let i = 0; i < count; i++) {
    const entry = start + 2 + i * 12;
    if (entry + 12 > bytes.length) return 1;
    if (read16(entry) === 0x0112 && read16(entry + 2) === 3 && read32(entry + 4) === 1) {
      const value = read16(entry + 8);
      return value >= 1 && value <= 8 ? value : 1;
    }
  }
  return 1;
}

export function webpExifOrientation(bytes: Buffer): number {
  let offset = 12;
  while (offset + 8 <= bytes.length) {
    const size = bytes.readUInt32LE(offset + 4);
    const start = offset + 8;
    if (size > bytes.length - start) return 1;
    if (bytes.toString('ascii', offset, offset + 4) === 'EXIF') {
      const chunk = bytes.subarray(start, start + size);
      const prefix = chunk.subarray(0, 6).equals(Buffer.from('Exif\0\0')) ? 6 : 0;
      return tiffOrientation(chunk.subarray(prefix));
    }
    offset = start + size + (size % 2);
  }
  return 1;
}
