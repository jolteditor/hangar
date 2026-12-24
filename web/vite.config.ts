import { appendFile, readdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { gzipSync } from 'node:zlib'
import react from '@vitejs/plugin-react'
import { defineConfig, type Plugin } from 'vite'

const FILES = 'dist/files'

const LICENSES = 'licenses.md'

/** The build knows of the programs in it, though not of the fonts. */
function tellFonts(): Plugin {
  return {
    name: 'tell-fonts',
    apply: 'build',
    async closeBundle() {
      for (const [name, folder] of [
        ['IBM Plex Sans', 'ibm-plex-sans'],
        ['JetBrains Mono', 'jetbrains-mono'],
      ]) {
        const license = await readFile(`node_modules/@fontsource/${folder}/LICENSE`, 'utf8')
        await appendFile(join(FILES, LICENSES), `\n## ${name} (OFL-1.1)\n\n${license}`)
      }
    },
  }
}

/** Adds a packed copy beside each file that gets much smaller, which the server sends instead. */
function pack(): Plugin {
  return {
    name: 'pack',
    apply: 'build',
    // After the others, as these change files.
    closeBundle: {
      order: 'post',
      sequential: true,
      async handler() {
        for (const file of await readdir(FILES, { recursive: true })) {
          if (/\.(js|css|html|svg|txt|md)$/.test(file)) {
            await writeFile(join(FILES, `${file}.gz`), gzipSync(await readFile(join(FILES, file)), { level: 9 }))
          }
        }
      },
    },
  }
}

export default defineConfig({
  plugins: [react(), tellFonts(), pack()],
  // The server has these files in it, and looks for them here when it is built.
  build: { outDir: FILES, license: { fileName: LICENSES }, assetsInlineLimit: 0 },
  server: {
    // `HANGAR_SERVER` is where a server runs that the pages are for.
    proxy: { '/api': { target: process.env.HANGAR_SERVER ?? 'http://127.0.0.1:7070', ws: true } },
  },
})
