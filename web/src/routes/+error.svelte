<script lang="ts">
  import { page } from "$app/state";
</script>

<!-- Errors, like SvelteKit's default error page: the status as the heading and the error's
     message below it. For an unknown route that is exactly 404 / "Not Found" — byte-identical
     to the kit default, and to the operator page's hardcoded 404 view (#74). -->
<h1>{page.status}</h1>
<p>{page.error?.message ?? "Not Found"}</p>
