/** @type {import('next').NextConfig} */
const nextConfig = {
  output: 'standalone',
  transpilePackages: ['@thinkgrid/snapbolt'],
  // Load the native addon at runtime instead of bundling it…
  serverExternalPackages: ['@thinkgrid/snapbolt-cli'],
  // …and make sure the standalone output ships it (binary + handler).
  outputFileTracingIncludes: {
    '/api/image': ['./node_modules/@thinkgrid/snapbolt-cli/**/*'],
  },
};

export default nextConfig;
