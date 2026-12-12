<script lang="ts">
	import { onMount } from 'svelte';
	import { createIdentityLinkMonitor, getAuthProvider } from '@banto/admin-core';
	import { IdentityLinkBanner } from '@banto/ui';
	import { readDesktopLink } from '#lib/banto/desktopLink.js';
	import { readUserSource, userSource } from '#lib/banto/identity.svelte.js';
	import { getBantoMode } from '#lib/banto/setup.js';
	import { sessionStore } from '#lib/session.svelte.js';

	const auth = getAuthProvider();
	const monitor = createIdentityLinkMonitor({
		read:
			getBantoMode() === 'tauri'
				? readDesktopLink
				: (auth.identityLink ?? (async () => ({ status: 'none' as const }))),
		sessionChanged: auth.onCredentialChanged
	});
	onMount(() => {
		void readUserSource();
	});
	$effect(() => {
		if (userSource.mode !== 'joined' || !sessionStore.identity?.accountId) return;
		monitor.start();
		return () => monitor.stop();
	});
</script>

{#if userSource.mode === 'joined' && sessionStore.identity?.accountId}
	<IdentityLinkBanner status={monitor.status} verifiedAt={monitor.verifiedAt} />
{/if}
