<script lang="ts">
  import { page } from "$app/state";
  import StudentDashboard from "#lib/StudentDashboard.svelte";
</script>

<!-- Keyed, so moving from one student to another builds a fresh stream and fresh state. -->
{#key page.params.id}
  <StudentDashboard student={page.params.id ?? ""} />
{/key}
