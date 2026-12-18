<script lang="ts">
	/**
	 * 接続カテゴリのルート（#359 chronogazer 分）。markup・state・関数は
	 * ConnectivitySection.svelte（co-located、移動なし）。
	 */
	import ConnectivitySection from '../ConnectivitySection.svelte';
	import AlarmFeedSection from '../AlarmFeedSection.svelte';
	import { isDemoBuild } from '#lib/banto/environment.js';
	import { isAdmin } from '#lib/permissions.js';
	import { sessionStore } from '#lib/session.svelte.js';
</script>

<div class="sections">
	<ConnectivitySection />
	{#if isAdmin(sessionStore.role) && !isDemoBuild()}
		{#key sessionStore.identity}
			<AlarmFeedSection />
		{/key}
	{/if}
</div>
