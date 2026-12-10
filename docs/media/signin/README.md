# Sign-in page screenshots (#52)

Every server-rendered sign-in page, in light and dark at 1280px and 375px:
`choose`, `code-entry`, `consent`, `continue-to`, `error`, `too-many`, `logout`,
`signed-out` and `not-allowed` (`<page>-<light|dark>-<1280|375>.png`).

Captured from the real public-mode demo by the gated tests in
`web/e2e/public.spec.ts` (each page driven by a real browser form flow; the
continue page is photographed by CDP while its refresh navigation is held,
and `too-many` by asking for emailed codes until the per-network limit
answers). One combination per invocation, because the demo server lives 120s:

```sh
cargo build --example public_demo
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages light-1280"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages light-375"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages dark-1280"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages dark-375"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture too-many light-1280"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture too-many light-375"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture too-many dark-1280"
SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture too-many dark-375"
```

`not-allowed` is not reachable through that shared demo — it has no allowlist,
so nobody is refused — so its four captures were driven through a temporary
copy of the same demo with an allowlist (`PublicConfig.allow`) containing only
GitHub id 424242: the stub account is id 1, login `demo`, so its GitHub
sign-in is refused with this page. A one-off script replicating the spec's
TLS-proxy shape drove the flow (`/auth/login`, *Continue with GitHub*) and
photographed the refusal. The copy and script were scaffolding for these
files and are not committed, because the shared harness demo must let
everyone in for the flow tests; nothing here is fabricated HTML.
