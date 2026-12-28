<script lang="ts">
	import {
		comparisons,
		evidenceTypes,
		resolutions,
		resolutionProblem,
		type Investigation,
		type Resolution
	} from '#lib/banto/dbCommandControl.js';
	let {
		item,
		submit,
		cancel
	}: { item: Investigation; submit: (id: number, input: Resolution) => void; cancel: () => void } =
		$props();
	let resolution = $state<Resolution['resolution'] | ''>('');
	let comparison = $state<Resolution['comparison'] | ''>('');
	let evidence = $state<Resolution['evidence'] | ''>('');
	let transactionsEnded = $state(false);
	const input = $derived<Resolution | null>(
		resolution && comparison && evidence
			? { resolution, comparison, evidence, transactionsEnded }
			: null
	);
	const problem = $derived(input ? resolutionProblem(item.result, input) : '');
	function finish(event: SubmitEvent) {
		event.preventDefault();
		if (!input || !transactionsEnded || problem) return;
		if (
			confirm(
				'調査 #' +
					item.id +
					' を「' +
					resolutions[input.resolution] +
					'」で終了しますか？ 元の保存結果は変わりません。'
			)
		)
			submit(item.id, input);
	}
</script>

<form onsubmit={finish}>
	<h4>調査 #{item.id} の照合結果</h4>
	<p>
		保存行が一致するだけでは今回の保存を証明できません。証明できない場合は「証明不能」で調査を終了できます。元の結果は変更されません。終了しても受付は停止したままで、「自動で戻す」も外れます（停止の保存も一緒に行います）。
	</p>
	<div class="fields">
		<label>
			照合区分<select required bind:value={comparison}>
				<option value="">選択してください</option>
				{#each Object.entries(comparisons) as [code, label] (code)}<option value={code}>
						{label}
					</option>{/each}
			</select>
		</label>
		<label>
			根拠<select required bind:value={evidence}>
				<option value="">選択してください</option>
				{#each Object.entries(evidenceTypes) as [code, label] (code)}<option value={code}>
						{label}
					</option>{/each}
			</select>
		</label>
		<label>
			保存判定<select required bind:value={resolution}>
				<option value="">選択してください</option>
				{#each Object.entries(resolutions) as [code, label] (code)}<option value={code}>
						{label}
					</option>{/each}
			</select>
		</label>
	</div>
	{#if problem}<p class="warning" role="alert">{problem}</p>{/if}
	<label>
		<input type="checkbox" required bind:checked={transactionsEnded} /> この案件の外部 DB 取引が終了したことを確認した
	</label>
	<div class="fields">
		<button type="submit" disabled={!input || !transactionsEnded || !!problem}>調査を終了</button>
		<button type="button" onclick={cancel}>照合入力を取り消す</button>
	</div>
</form>

<style>
	form {
		padding: 0.8rem;
		background: var(--banto-bg);
		border-radius: var(--banto-radius);
	}
	h4 {
		margin: 0;
	}
</style>
