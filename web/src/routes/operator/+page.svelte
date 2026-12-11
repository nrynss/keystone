<script lang="ts">
  import StudentList from "#lib/StudentList.svelte";
</script>

<!-- The operator's all-students list (#74). Nothing links here: in public mode the server
     answers this path with its unknown-path 404 to everyone but the configured operator,
     and in local mode (loopback trust, no sign-in) it serves the same chooser as `/`. -->
<svelte:head>
  <title>Students · Keystone</title>
</svelte:head>

<StudentList />
