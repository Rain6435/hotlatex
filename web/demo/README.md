# Public demo

Puts the web editor online with full LaTeX, as static files on
[Cloudflare Workers](https://developers.cloudflare.com/workers/static-assets/). The free plan is
enough: it has [no limit or charge for requests to static files](https://developers.cloudflare.com/workers/static-assets/billing-and-limitations),
and takes 20,000 files of up to 25 MiB each. The demo has about 18,900 files and 1.8 GB in all; a
first visit loads about 15 MB. The command line tool downloads its TeX files from there, too.

## Build

Build the TeX files as described in [tools/xetex-wasm](../../tools/xetex-wasm/README.md) and
[tools/pdftex-wasm](../../tools/pdftex-wasm/README.md), and if you like
[tools/luatex-wasm](../../tools/luatex-wasm/README.md), including their source code, and put them at
`web/public/tex`. Then, in `web/`:

```sh
npm run build:demo
```

The site is now in `web/demo/dist`. Look at it with
`npx wrangler@4.177.0 dev --config demo/wrangler.jsonc`.

## Publish

This needs a free Cloudflare account and, for the ready-made site, only Node.js. In `web/`:

```sh
npx wrangler@4.177.0 login
npm run deploy:demo
```

The first command opens the browser to sign in. The second uploads the site and prints its address,
`https://hotlatex.<your-subdomain>.workers.dev`. Later uploads only send files that have changed.
A domain of your own can be added in the Cloudflare dashboard, under the Worker's domain settings.

`npx wrangler@4.177.0 delete --config demo/wrangler.jsonc` takes the site offline.

## Licenses

`pdftex.wasm`, `luahbtex.wasm` and `xetex.wasm` contain code under the GNU GPL, so the site has to offer its source code.
`build.sh` puts it on the site itself, with the license texts of everything else, and links it all from
`licenses.html`. Don't remove `tex/source` or that page, and pack the source again whenever the
engines are rebuilt.
