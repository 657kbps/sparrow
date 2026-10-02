// Image resizing strategy adapted from pi-coding-agent 0.87.1, utils/image-resize-core.ts.
// See ../PI-LICENSE. Photon remains an independent dependency, not the pi SDK.

import { setImmediate } from 'node:timers/promises';
import type { ImageContent, ModelImageResizeOptions } from '@earendil-works/pi-ai';
import { imageSize } from 'image-size';
import { throwIfAborted } from '../file-mutation-queue';
import { webpExifOrientation } from './orientation';

export const MAX_IMAGE_FILE_BYTES = 20 * 1024 * 1024;
export const MAX_IMAGE_PIXELS = 25_000_000;
export const DEFAULT_IMAGE_MAX_BYTES = 4.5 * 1024 * 1024;

type ImageMime = 'image/png' | 'image/jpeg' | 'image/gif' | 'image/webp' | 'image/bmp';
export interface ImageInfo {
  mimeType: ImageMime;
  width: number;
  height: number;
  orientation: number;
}

/** Detect from bytes rather than extensions, then use the library to validate header dimensions. */
export function detectImage(bytes: Buffer): ImageInfo | null {
  let mimeType: ImageMime | null = null;
  if (bytes.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])))
    mimeType = 'image/png';
  else if (bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255) mimeType = 'image/jpeg';
  else if (['GIF87a', 'GIF89a'].includes(bytes.toString('ascii', 0, 6))) mimeType = 'image/gif';
  else if (bytes.toString('ascii', 0, 4) === 'RIFF' && bytes.toString('ascii', 8, 12) === 'WEBP')
    mimeType = 'image/webp';
  else if (
    bytes.length >= 26 &&
    bytes.toString('ascii', 0, 2) === 'BM' &&
    bytes.readUInt32LE(6) === 0
  )
    mimeType = 'image/bmp';
  if (mimeType === null) return null;
  if (bytes.length > MAX_IMAGE_FILE_BYTES)
    throw new Error('Image file exceeds the 20 MiB input limit. Resize it before reading.');
  const dimensions = imageSize(bytes);
  const { width, height } = dimensions;
  if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width <= 0 || height <= 0)
    throw new Error('Invalid image dimensions.');
  if (width * height > MAX_IMAGE_PIXELS)
    throw new Error('Image exceeds the 25 megapixel decode limit. Resize it before reading.');
  return {
    mimeType,
    width,
    height,
    orientation:
      mimeType === 'image/webp' ? webpExifOrientation(bytes) : (dimensions.orientation ?? 1),
  };
}

export async function processImage(
  bytes: Buffer,
  info: ImageInfo,
  signal: AbortSignal,
  options: ModelImageResizeOptions = {},
): Promise<{ image: ImageContent; hints: string[] }> {
  const maxWidth = Math.min(options.maxWidth ?? 2000, 2000);
  const maxHeight = Math.min(options.maxHeight ?? 2000, 2000);
  const maxBytes = Math.min(options.maxBytes ?? DEFAULT_IMAGE_MAX_BYTES, DEFAULT_IMAGE_MAX_BYTES);
  const jpegQuality = options.jpegQuality ?? 80;
  if (
    ![maxWidth, maxHeight, maxBytes].every((value) => Number.isSafeInteger(value) && value > 0) ||
    !Number.isInteger(jpegQuality) ||
    jpegQuality < 1 ||
    jpegQuality > 100
  )
    throw new Error('Invalid image resize limits.');
  throwIfAborted(signal);
  const photon = await import('@silvia-odwyer/photon-node');
  throwIfAborted(signal);
  let image: InstanceType<typeof photon.PhotonImage> | null = null;
  try {
    image = photon.PhotonImage.new_from_byteslice(bytes);
    if (image.get_width() <= 0 || image.get_height() <= 0)
      throw new Error('Unable to decode image.');
    // A WASM codec call is synchronous; give pending cancellation a chance before further work.
    await setImmediate();
    throwIfAborted(signal);
    // Normalize JPEG/WebP EXIF orientation before resizing or re-encoding.
    if (info.orientation >= 5 && info.orientation <= 8) {
      const rotated = photon.rotate(image, info.orientation <= 6 ? 90 : 270);
      image.free();
      image = rotated;
    }
    if ([2, 3, 5, 7].includes(info.orientation)) photon.fliph(image);
    if ([3, 4].includes(info.orientation)) photon.flipv(image);
    const originalWidth = image.get_width();
    const originalHeight = image.get_height();
    const makeResult = (data: string, mimeType: string, width: number, height: number) => {
      const hints: string[] = [];
      if (mimeType !== info.mimeType)
        hints.push(`[Image converted from ${info.mimeType} to ${mimeType}.]`);
      if (width !== originalWidth || height !== originalHeight)
        hints.push(
          `[Image resized from ${originalWidth}x${originalHeight} to ${width}x${height}.]`,
        );
      return { image: { type: 'image' as const, data, mimeType }, hints };
    };
    const encodedSize = Math.ceil(bytes.length / 3) * 4;
    if (
      info.mimeType !== 'image/bmp' &&
      info.orientation === 1 &&
      originalWidth <= maxWidth &&
      originalHeight <= maxHeight &&
      encodedSize < maxBytes
    ) {
      throwIfAborted(signal);
      return makeResult(bytes.toString('base64'), info.mimeType, originalWidth, originalHeight);
    }
    const scale = Math.min(1, maxWidth / originalWidth, maxHeight / originalHeight);
    let width = Math.max(1, Math.round(originalWidth * scale));
    let height = Math.max(1, Math.round(originalHeight * scale));
    const qualities = [
      ...new Set([jpegQuality, 85, 70, 55, 40].filter((quality) => quality <= jpegQuality)),
    ];
    while (true) {
      await setImmediate();
      throwIfAborted(signal);
      const resized = photon.resize(image, width, height, photon.SamplingFilter.Lanczos3);
      try {
        // Prefer PNG (including transparency) when it fits, then JPEG with decreasing quality.
        const png = Buffer.from(resized.get_bytes()).toString('base64');
        if (Buffer.byteLength(png) < maxBytes) return makeResult(png, 'image/png', width, height);
        for (const quality of qualities) {
          await setImmediate();
          throwIfAborted(signal);
          const jpeg = Buffer.from(resized.get_bytes_jpeg(quality)).toString('base64');
          if (Buffer.byteLength(jpeg) < maxBytes)
            return makeResult(jpeg, 'image/jpeg', width, height);
        }
      } finally {
        resized.free();
      }
      if (width === 1 && height === 1) break;
      width = width === 1 ? 1 : Math.max(1, Math.floor(width * 0.75));
      height = height === 1 ? 1 : Math.max(1, Math.floor(height * 0.75));
    }
    throw new Error('Image could not be resized below the inline image size limit.');
  } finally {
    image?.free();
  }
}
