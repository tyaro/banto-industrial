import { guardCategory } from '../categories';

export async function load({ parent }) {
	const { categories } = await parent();
	guardCategory(categories, 'reports');
}
