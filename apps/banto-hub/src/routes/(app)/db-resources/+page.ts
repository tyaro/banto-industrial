import { redirect } from '@sveltejs/kit';
import { IS_DEMO_BUILD, resolveAppPath } from '#lib/navigation.js';
import { isAdmin } from '#lib/permissions.js';
import { sessionStore } from '#lib/session.svelte.js';

export async function load({ parent }) {
	await parent();
	if (IS_DEMO_BUILD || !isAdmin(sessionStore.role)) {
		redirect(307, resolveAppPath(IS_DEMO_BUILD ? '/tags' : '/status'));
	}
}
