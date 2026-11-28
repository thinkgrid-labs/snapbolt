// Derived JPEG fixtures for the resource benchmarks (progressive, grayscale,
// EXIF-rotated). The Rust fixtures (medium/large/small/alpha/input.webp/bomb)
// come from `memprofile --make-fixtures`; run that first.
//
//   node benchmarks/resource/fixtures.mjs <fixtures-dir>
import sharp from 'sharp';
import path from 'node:path';

const dir = process.argv[2];
if (!dir) throw new Error('usage: fixtures.mjs <fixtures-dir>');
const f = (name) => path.join(dir, name);

await sharp(f('large.jpg')).jpeg({ quality: 90, progressive: true }).toFile(f('large-progressive.jpg'));
await sharp(f('medium.jpg')).grayscale().jpeg({ quality: 88 }).toFile(f('gray.jpg'));
await sharp(f('medium.jpg')).withMetadata({ orientation: 6 }).jpeg({ quality: 90 }).toFile(f('rotated.jpg'));
console.log(`fixtures written to ${dir}`);
