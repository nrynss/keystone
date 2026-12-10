# Sign-in page screenshots (#52)

Every server-rendered sign-in page, in light and dark at 1280px and 375px:
`choose`, `code-entry`, `consent`, `continue-to`, `error`, `too-many`, `logout`
and `signed-out` (`<page>-<light|dark>-<1280|375>.png`). The ninth page,
`not-allowed` (a GitHub login that is not on the server's allowlist), is not
here: the e2e demo (`examples/public_demo.rs`) has no allowlist, so nobody is
refused through it; it renders through the same panel as `error`.

Captured from the real public-mode demo by the gated tests in
`web/e2e/public.spec.ts` (each page driven by a real browser form flow; the
continue page is photographed by CDP while its refresh navigation is held,
and `too-many` by asking for emailed codes until the per-network limit
answers):

```sh
cargo build --example public_demo
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture too-many"
```
