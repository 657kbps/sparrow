import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { test } from 'node:test';
import { PhotonImage } from '@silvia-odwyer/photon-node';
import { imageSize } from 'image-size';
import { imageBytes } from '../../testing/images';
import { detectImage, MAX_IMAGE_FILE_BYTES, processImage } from './image';
import { webpExifOrientation } from './orientation';

const signal = new AbortController().signal;
function info(bytes: Buffer) {
  const detected = detectImage(bytes);
  assert.ok(detected);
  return detected;
}
function exif(orientation: number): Buffer {
  const bytes = Buffer.from('49492a0008000000010012010300010000000100000000000000', 'hex');
  bytes.writeUInt16LE(orientation, 18);
  return bytes;
}
function withOrientation(format: 'jpeg' | 'webp', orientation: number): Buffer {
  const bytes = imageBytes(format);
  if (format === 'jpeg') {
    const metadata = Buffer.concat([Buffer.from('Exif\0\0'), exif(orientation)]);
    const header = Buffer.from([255, 225, 0, 0]);
    header.writeUInt16BE(metadata.length + 2, 2);
    return Buffer.concat([bytes.subarray(0, 2), header, metadata, bytes.subarray(2)]);
  }
  const metadata = exif(orientation);
  const header = Buffer.alloc(8);
  header.write('EXIF');
  header.writeUInt32LE(metadata.length, 4);
  const output = Buffer.concat([bytes, header, metadata]);
  output.writeUInt32LE(output.length - 8, 4);
  return output;
}

test('image processing normalizes JPEG and WebP EXIF rotations before returning attachments', async () => {
  for (const format of ['jpeg', 'webp'] as const) {
    for (const orientation of [2, 3, 4, 5, 6, 7, 8]) {
      const bytes = withOrientation(format, orientation);
      assert.equal(info(bytes).orientation, orientation);
      const processed = await processImage(bytes, info(bytes), signal);
      const dimensions = imageSize(Buffer.from(processed.image.data, 'base64'));
      assert.equal(dimensions.width, orientation >= 5 ? 1 : 2);
      assert.equal(dimensions.height, orientation >= 5 ? 2 : 1);
      assert.equal(processed.image.mimeType, 'image/png');
    }
  }
});

test('WebP EXIF scanner tolerates invalid chunk sizes, offsets and orientation values', () => {
  const bytes = withOrientation('webp', 99);
  assert.equal(webpExifOrientation(bytes), 1);
  const start = bytes.indexOf(Buffer.from('EXIF'));
  assert.ok(start >= 0);
  bytes.writeUInt32LE(0xffffffff, start + 4);
  assert.equal(webpExifOrientation(bytes), 1);
  const badOffset = withOrientation('webp', 6);
  badOffset.writeUInt32LE(0xffffffff, start + 8 + 4);
  assert.equal(webpExifOrientation(badOffset), 1);
  assert.equal(webpExifOrientation(Buffer.alloc(0)), 1);
});

test('image byte budgets trigger JPEG fallback and further dimension reduction', async () => {
  const pixels = randomBytes(256 * 256 * 4);
  for (let i = 3; i < pixels.length; i += 4) pixels[i] = 255;
  const fixture = new PhotonImage(pixels, 256, 256);
  let bytes: Buffer;
  try {
    bytes = Buffer.from(fixture.get_bytes());
  } finally {
    fixture.free();
  }
  const jpeg = await processImage(bytes, info(bytes), signal, { maxBytes: 10_000 });
  assert.equal(jpeg.image.mimeType, 'image/jpeg');
  assert.ok(jpeg.image.data.length < 10_000);
  const small = await processImage(bytes, info(bytes), signal, { maxBytes: 1000 });
  assert.ok(small.image.data.length < 1000);
  assert.ok(imageSize(Buffer.from(small.image.data, 'base64')).width < 256);
  await assert.rejects(
    processImage(bytes, info(bytes), signal, { maxBytes: 1 }),
    /could not be resized/,
  );
});

test('PNG resizing preserves transparency when the lossless output fits', async () => {
  const pixels = new Uint8Array(4 * 2 * 4).fill(255);
  for (let i = 3; i < pixels.length; i += 4) pixels[i] = 0;
  const fixture = new PhotonImage(pixels, 4, 2);
  let bytes: Buffer;
  try {
    bytes = Buffer.from(fixture.get_bytes());
  } finally {
    fixture.free();
  }
  const processed = await processImage(bytes, info(bytes), signal, { maxWidth: 2, maxHeight: 1 });
  assert.equal(processed.image.mimeType, 'image/png');
  const decoded = PhotonImage.new_from_byteslice(Buffer.from(processed.image.data, 'base64'));
  try {
    assert.equal(decoded.get_raw_pixels()[3], 0);
  } finally {
    decoded.free();
  }
});

test('image processing rejects excessive input sizes, invalid profiles and cancellation', async () => {
  const large = Buffer.alloc(MAX_IMAGE_FILE_BYTES + 1);
  imageBytes().copy(large);
  assert.throws(() => detectImage(large), /20 MiB input limit/);
  const bytes = imageBytes();
  for (const options of [
    { maxWidth: 0 },
    { maxHeight: -1 },
    { maxBytes: 0 },
    { maxBytes: 0.5 },
    { jpegQuality: 101 },
  ]) {
    await assert.rejects(
      processImage(bytes, info(bytes), signal, options),
      /Invalid image resize limits/,
    );
  }
  await assert.rejects(processImage(bytes, info(bytes), AbortSignal.abort()), /Operation aborted/);
  const controller = new AbortController();
  const pending = processImage(bytes, info(bytes), controller.signal, { maxWidth: 1 });
  controller.abort();
  await assert.rejects(pending, /Operation aborted/);
});
