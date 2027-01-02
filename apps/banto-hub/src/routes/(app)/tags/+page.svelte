<script lang="ts">
	/**
	 * タグ登録（tags）CRUD 画面。plc-connections/collection-groups と同じ
	 * シンプル型を反復した新規作成（実装指示: 「tags 画面は 1737 行版
	 * （一括/連続登録込み）をコピーしない」）。
	 *
	 * T13-1（2026-08-08、docs/archive/ux-plan.md §4b）: master-detail レイアウトへ
	 * 刷新。左は ConnectionTree（接続→収集グループの2階層、banto の
	 * BantoTree を流し込むアプリ側コンポーネント。#1179 PR2a まで自前の TreeView）、右はツールバー
	 * + 画面全高の BantoGrid。フォームは通常登録・行クリック編集・連続
	 * 登録・CSVインポートの4フローすべてを Drawer（汎用部品、右スライド
	 * オーバー）に収める。フォームの状態管理・検証・dry-run フローの
	 * ロジックは旧インライン版から変更していない（`drawerMode` が
	 * 旧 `mode`/`selected` の可視状態を統合しただけ）。
	 *
	 * フォーム項目は `TagInput`（tagRegistryAdmin.ts、
	 * `banto_hub_core::rest::TagPayload` と同型）に1:1対応する。数値項目は
	 * すべて文字列で保持し、空欄 = 未設定（`toInput` で `undefined` に
	 * 変換 - JSON.stringify がフィールド自体を省略し、バックエンドの
	 * `#[serde(default)]` が `None` として受け取る）。`stringLength` は
	 * `dataType === 'string'` のときのみ表示・送信する（`MIN_STRING_LENGTH`/
	 * `MAX_STRING_LENGTH` はヒント表示のみ - 実際の検証はバックエンド）。
	 *
	 * #1253（docs/hub/banto-hub-ui-improvement-proposal.md §ドック型の配置）: 枠を
	 * `@banto/ui` の `ThreePaneLayout` から `@banto/dock-svelte` の `ThreePaneDock` へ
	 * 載せ替えた（左 = 接続とグループのツリー、中央 = タグ一覧・設定のタブ、右 = 属性 =
	 * 今までの非モーダルの編集ペイン。タグモニタと同じ配線）。選択中の対象とタブは
	 * 今までどおり URL（`?target=`・`&tab=`）、パネルの配置は利用者ごとの保存
	 * （`#lib/dockLayoutStore.ts`＝banto の `createDockLayoutStore`、キー `tags`）で URL には載せない。
	 *
	 * - 保たれる物は 2 つに分かれる（PR #1269 のレビュー）:
	 *   - **バインドした値**（`editForm`・`createForm` など）はページの状態にあるので、
	 *     広い ⇄ 狭いの切り替え（フォームが右の pane と `<Drawer>`／`<Modal>` の間で
	 *     入れ替わる）でも残る。
	 *   - **フォームの DOM・IME の変換の途中・キャレット・スクロール**は、右（属性）を
	 *     据え置き（`persistent`）にしたことで、**広い表示の中で**隠す（✕・メニュー・
	 *     ツールバー）・浮かせる・ドッキングし直す・「既定に戻す」をしたときだけ残る。
	 *     広い ⇄ 狭いの切り替えでは `{#if editPaneOpen}` のフォームと Drawer／Modal の中の
	 *     フォームが入れ替わるので残らない（`persistent` が保つのは外側の pane）。
	 *   中身を捨てる `closePanel` はこのページでは呼ばない。
	 * - 狭い幅（ビューポート判定）は部品の狭い表示に任せ、ツリーは左端の帯から引き出す
	 *   （Esc・外の押下・選択で戻り、フォーカスは帯のタブへ。#378・#381 の約束の置き換え）。
	 *   編集のフォームは今までどおり狭い幅ではモーダルの `<Drawer>`／`<Modal>` に出す
	 *   （右は帯に退くが、引き出しても案内だけ）。
	 *
	 * #1255（docs/hub/banto-hub-ui-improvement-proposal.md §HUB への当てはめ、統合の段階 ②、
	 * 2026-11-21 オーナー決定）: タグ一覧の表に読み取り専用の列「現在値」「品質」「時刻」を足した
	 * （全ロールに出す）。値はタグモニタと同じ WS 購読
	 * （`#lib/banto/tagValueStream.svelte.ts`）で、購読の範囲はツリーで選んだ範囲（「すべて」なら
	 * 全タグ。見えている行だけの購読は段階 3）。行との対応は外部名（`externalNameForTag`）。
	 * 値は別のマップで持ち、行・選択・保留中の編集は書き換えない。接続の状態（再接続中・
	 * バックプレッシャ切断・止まっている間）は中央のツールバーに出し、再接続の間は古い値を
	 * 出さない（`monitorCellDisplay`）。
	 *
	 * #1255 段階 ③（2026-11-21）: タグモニタ `/monitor` をこのページに吸収し、ルートごと消した。
	 * `?focus=`（確認対象、`tagsViewSearch`・`parseFocus`）は該当行を持続的に強調し、値・品質が
	 * 変わった行は一瞬強調する（`valueStream.isFlashing`）。列の見出しは止まっている間も
	 * 「現在値」「品質」のまま（`BantoGrid` は列の見出しを作り直すとグリッドごと作り直され、
	 * 並べ替え・列幅・スクロールを失うため。止まっている旨はツールバーの接続状態が出す）。
	 */
	import { onDestroy, tick, untrack } from 'svelte';
	import { innerWidth } from 'svelte/reactivity/window';
	import { page } from '$app/state';
	import { BantoGrid, type CellEdit, type GridColumn } from '@banto/grid-svelte';
	import { currentSessionScope, isProviderError } from '@banto/admin-core';
	import { keepToastsClear } from '@banto-industrial/toast-clearance';
	import { toastStore } from '#lib/toast.svelte.js';
	import { deferredDelete } from '#lib/banto/deferredDelete.svelte.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { mobileNavStore } from '#lib/mobileNav.svelte.js';
	import { sharedTreeTarget } from '#lib/treeSelection.svelte.js';
	import { createTagValueStream } from '#lib/banto/tagValueStream.svelte.js';
	import { buildWatchRowViews } from '#lib/watchRows.js';
	import {
		WATCH_PANEL_TITLE,
		canPopOutPanel,
		createLayoutSaveWatch,
		popOutStorageKey
	} from '#lib/watchPopOut.js';
	import { createAppPanelPopOut } from '#lib/banto/popOut.js';
	import {
		tagValueCell,
		tagValueSortKey,
		tagValueTime,
		tagValueTimeSortKey
	} from '#lib/banto/tagValueCells.js';
	import { createTagStopReasonResolver, liveConnectionIds } from '#lib/banto/tagStopReason.js';
	import { runControl } from '#lib/banto/runControl.svelte.js';
	import {
		MISSING_TREE_TARGET_MESSAGE,
		parseFocus,
		parseTagsView,
		resolveTagsView,
		sameTagsView,
		sameTreeTarget,
		tagsViewSearch,
		type TagsTab,
		type TagsView
	} from '#lib/banto/tagsView.js';
	import {
		canRestoreFocusTo,
		ConfirmDialog,
		Drawer,
		focusablesIn,
		hasVisibleLayerAbove,
		Menu,
		MenuItem,
		MenuSeparator,
		Modal,
		restoreFocus,
		Tabs
	} from '@banto/ui';
	import {
		createDockState,
		defaultDockMessages,
		createThreePaneLayoutTarget,
		ThreePaneDock,
		type DockCapabilities,
		type DockLayout,
		type DockNode
	} from '@banto/dock-svelte';
	import { createHubDockLayoutStore } from '#lib/dockLayoutStore.js';
	import { routeNames, type WriteRoute } from '#lib/banto/groupWritePermission.js';
	import {
		alreadyShown,
		newlyWritableConfirm,
		type NewlyWritable,
		type NewlyWritableConfirm
	} from '#lib/banto/newlyWritable.js';
	import { listPendingChanges } from '#lib/banto/pendingChangesAdmin.js';
	import NewlyWritableNotice from '#lib/components/NewlyWritableNotice.svelte';
	import LogPanel from '#lib/components/LogPanel.svelte';
	import TagWritePanel from '#lib/components/TagWritePanel.svelte';
	import WatchPanel, { type WatchRowView } from '#lib/components/WatchPanel.svelte';
	import { createWatchListStore, type WatchSaveStatus } from '#lib/watchListStore.js';
	import { WATCH_LIMIT, checkIdsConcurrently, type WatchOp } from '#lib/watchList.js';
	import { createLogFeedState } from '#lib/banto/logFeedState.svelte.js';
	import { lowScreenLogBand } from '#lib/dockLogBand.svelte.js';
	import { createRightAutoCollapse } from '#lib/dockRightAutoCollapse.svelte.js';
	import { canWriteResources, isAdmin } from '#lib/permissions.js';
	import { getOpcUaSettings } from '#lib/banto/opcuaSettingsAdmin.js';
	import { opcUaNodeIdLines } from '#lib/banto/opcuaNodeId.js';
	import ConnectionTree from '#lib/components/ConnectionTree.svelte';
	import TreeContextMenu from '#lib/components/TreeContextMenu.svelte';
	import ConnectionDrawer from '#lib/components/ConnectionDrawer.svelte';
	import GroupPublicationPanel from '#lib/components/GroupPublicationPanel.svelte';
	import GroupWritePermissionPanel from '#lib/components/GroupWritePermissionPanel.svelte';
	import CollectionGroupDrawer from '#lib/components/CollectionGroupDrawer.svelte';
	import type { ConnectionTreeNodeData } from '#lib/components/connectionTreeTypes.js';
	import {
		listTags,
		createTag,
		updateTag,
		deleteTag,
		getTagPresence,
		listCollectionGroups,
		listPlcConnections,
		listDrivers,
		createTagsBatch,
		updateTagsBatch,
		getGroupWritePermission,
		getTag,
		tagSaveConflictMessage,
		TagRevisionConflictError,
		deleteTagsBatch,
		isTagRevisionConflictError,
		MIN_STRING_LENGTH,
		MAX_STRING_LENGTH,
		MAX_COMMENT_LENGTH,
		MIN_DECIMALS,
		MAX_DECIMALS,
		TAG_KIND_OPTIONS,
		CALC_CONNECTION_NAME,
		MEM_CONNECTION_NAME,
		DB_TAG_KIND,
		DB_TAG_ALLOWED_DATA_TYPES,
		MODBUS_ONLY_DATA_TYPES,
		MAX_DB_COLUMN_NAME_LEN,
		isDbSourceConnection,
		isValidDbColumnAddress,
		describeCollectionGroup,
		type Tag,
		type TagInput,
		type TagDataType,
		type TagKind,
		type TagWriteKind,
		type StringEncoding,
		type CollectionGroup,
		type PlcConnection,
		type PlcProtocol,
		type DriverInfo,
		type DescribeColumn,
		type BatchTagsResult,
		type BatchTagsUpdateResult,
		type BatchTagsDeleteResult,
		type BatchTagUpdateRow,
		type BatchTagFieldError,
		type ParseAddressItem,
		type ParsedAddress,
		parseTagAddresses,
		isVirtualConnection
	} from '#lib/banto/tagRegistryAdmin.js';
	import {
		buildBulkEnableRows,
		buildBulkMoveRows,
		formatTagsBulkDeleteConfirmMessage,
		hasMixedTagKinds,
		summarizeBulkChange,
		type BulkChangeSummary
	} from '#lib/banto/tagBulkOps.js';
	import {
		applyTagCellOverrides,
		buildTagCellEditBatch,
		mergeTagCellEdits,
		type EditableTagField,
		type TagCellEditInput
	} from '#lib/banto/tagCellEdit.js';
	import { getHubStatus, type StatusResponse } from '#lib/banto/hubStatus.js';
	import { getLocalAdminStatus, type LocalAdminStatus } from '#lib/banto/localAdmin.js';
	import {
		buildContinuousParams,
		computeContinuousTags,
		MAX_CONTINUOUS_COUNT,
		nextNamePatternOnParsed,
		nextStartNumberOnParsed,
		type ContinuousFormState,
		type ContinuousRegistrationResult
	} from '#lib/banto/continuousRegistration.js';
	import {
		allocateStructFields,
		detectStructAddressCollisions,
		manualStructRows,
		structRowsToTagInputs,
		type StructAllocationResult,
		type StructCollision,
		type StructField
	} from '#lib/banto/structRegistration.js';
	import { existingTagsKey, fetchExistingSpans } from '#lib/banto/addressSpan.js';
	import {
		computeOffsetCopy,
		offsetCopyRowsToTagInputs,
		type OffsetCopyResult
	} from '#lib/banto/offsetCopy.js';
	import {
		exportTagsCsv,
		parseTagsCsv,
		parseCsv,
		stripBom,
		buildTagCsvTemplate,
		buildErrorRowsCsv,
		checkCsvSizeLimit,
		checkCsvRowLimit,
		type ImportTagsCsvResult,
		type ParsedCsvTagRow,
		type CsvRowError
	} from '#lib/banto/tagCsv.js';
	import {
		classifyCsvUpdate,
		resolveCsvCanonicalAddresses,
		type CanonicalAddressByLine,
		type CsvUpdateClassification,
		type CsvUpdateRow,
		type CsvRowCategory
	} from '#lib/banto/tagCsvDiff.js';
	import { parseOptionalNumber } from '#lib/banto/tagFormNumeric.js';
	import {
		DISPLAY_SCALING_FIELDS,
		DISPLAY_SCALING_VALUE_FIELDS,
		WRITE_SAFETY_FIELDS,
		hasFieldError,
		hasAnyFieldValue,
		buildConfirmExternalName,
		environmentLabel,
		fieldErrorsFromList,
		displayTagKind,
		tagKindOptionLabel
	} from '#lib/banto/tagFormLayout.js';
	import { addressHelpFor } from '#lib/banto/tagAddressHelp.js';
	import {
		dataTypeOptionsFor as dataTypeOptionsForConnection,
		type DataTypeOption
	} from '#lib/banto/tagDataTypeOptions.js';
	import { carryFormForNext } from '#lib/banto/tagFormCarry.js';
	import { buildDuplicateFormValues } from '#lib/banto/tagDuplicate.js';
	import { nextTagNameOnAddressChange } from '#lib/banto/tagNamePrefill.js';
	import { tagFormToInput, type TagFormState as FormState } from '#lib/banto/tagFormInput.js';
	import {
		copyBecomesWritable,
		READ_ONLY_MARK_LABEL,
		hasClearableMark,
		isNeverWritable,
		isReadOnlyGroup,
		writeKindTraits,
		keepsSavedWritable,
		predictedReason,
		writableCellLabel,
		writePermissionLabel,
		type TagWriteTraits
	} from '#lib/banto/tagWritePermission.js';
	import {
		effectiveWriteKind,
		HEARTBEAT_HELP,
		WRITE_KIND_LABELS,
		writeKindWillReset
	} from '#lib/banto/heartbeat.js';
	import {
		tagsFocusHref,
		resolveRegistrationTarget,
		type RegistrationTarget,
		type TreeSelectionForPreset
	} from '#lib/banto/tagOnboarding.js';
	import { isFormDirty } from '#lib/banto/formDirty.js';
	import {
		buildExternalName,
		findReferencingComputedTags,
		formatDeleteConfirmMessage
	} from '#lib/banto/tagDeleteImpact.js';
	import { diffFormRecords, type ConflictFieldDiff } from '#lib/banto/tagConflictDiff.js';
	import {
		resolveTreeContextMenuItemsForRole,
		type TreeContextMenuItemAction
	} from '#lib/banto/tagTreeContextMenu.js';
	import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
	import {
		checkExpression,
		fetchExpressionFunctions,
		shouldCheckExpression,
		ExpressionCheckController,
		type ExpressionCheckResult,
		type ExpressionFunction
	} from '#lib/banto/expressionCheck.js';
	import { blockedInsertTargets, type InsertCandidateTag } from '#lib/banto/expressionInsert.js';
	import {
		buildCompletionIndex,
		completionCandidates,
		completionContextAt,
		completionContextMatchesCaret,
		completionInsertion,
		clampCompletionIndex,
		shouldOpenCompletion,
		type CompletionCandidate,
		type CompletionContext
	} from '#lib/banto/expressionCompletion.js';
	import CompletionPopup, {
		COMPLETION_LISTBOX_ID,
		completionOptionId
	} from '#lib/components/CompletionPopup.svelte';

	/**
	 * R2b-6d-2b: タグ画面で `GET /api/drivers` を 1 回読んで id で引けるようにする。読めなくても
	 * 画面は動く（失敗時は空のままで、ホストの表と未選択の説明に落ちる）。
	 */
	let drivers: DriverInfo[] = $state.raw([]);
	/** 一覧の取得が済んだか（失敗も済み扱い）。未着と「届いたが載っていない」を区別する。 */
	let driversLoaded = $state(false);

	async function loadDrivers(): Promise<void> {
		try {
			drivers = await listDrivers();
		} catch {
			drivers = [];
		}
		driversLoaded = true;
	}

	/** 接続のプロトコル（= ドライバの id）に対応する記述子。ホストの接続・未選択・未着は `undefined`。 */
	function driverFor(protocol: PlcProtocol | undefined): DriverInfo | undefined {
		return protocol === undefined ? undefined : drivers.find((d) => d.id === protocol);
	}

	/**
	 * データ型プルダウンの選択肢。ドライバの接続は `supportedKinds`、それ以外はホストの表
	 * （`#lib/banto/tagDataTypeOptions`）。#325（2026-09-08 オーナー決定）: 64bit 型は
	 * ホストの表では `push` だけが出す（サーバー側 `banto-tags` が最終防衛線として拒否する）。
	 */
	function dataTypeOptionsFor(protocol: PlcProtocol | undefined): DataTypeOption[] {
		return dataTypeOptionsForConnection(protocol, driverFor(protocol), driversLoaded);
	}

	/**
	 * T18-5a（docs/hub/banto-hub-t18-design.md「T18-5a 大量タグ性能」第1段）:
	 * 一括登録/更新のプレビュー表（連続登録・CSV新規・CSV更新差分・一括操作
	 * 差分の4箇所）は最大 MAX_CSV_ROWS（10,000行）まで全件を DOM 描画して
	 * いたため、大規模 CSV では描画が重くなる。検証（dryRun）・適用
	 * （createTagsBatch/updateTagsBatch 等）・件数サマリ・エラー一覧は
	 * 引き続き全件を対象にしたまま、`{#each}` に渡す配列だけ先頭
	 * PREVIEW_DISPLAY_LIMIT 件に絞る（サーバーページング/windowed grid化
	 * する第2段は別途対応）。
	 *
	 * 上限は連続登録の最大点数 MAX_CONTINUOUS_COUNT（=1000）に合わせる:
	 * 連続登録プレビュー（最大1000行）は全件表示のままにし（1000行は許容
	 * 範囲で、`banto-hub-tags-continuous.spec.ts` の「点数1000 →
	 * プレビュー1000件」も維持される）、真に重い CSV インポート
	 * （最大 MAX_CSV_ROWS=10000 行）だけが上限化される（10000→1000 で
	 * DOM 描画を1桁削減）。
	 */
	const PREVIEW_DISPLAY_LIMIT = 1000;

	const canWrite = $derived(canWriteResources(sessionStore.role));

	function errorMessage(err: unknown): string {
		if (!isProviderError(err)) return String(err);
		// 422 の `message` は固定の英文なので、サーバーの理由（一括の操作の断りなど）を出す。
		if (err.body.kind === 'validation' && err.body.field_errors.length > 0) {
			return err.body.field_errors.map((e) => e.message).join(' / ');
		}
		return err.message;
	}

	/**
	 * #342 段階A: `tagFields` snippet の式欄（`#tag-expression`）へ渡す、
	 * create/edit それぞれの `ExpressionCheckController` インスタンスの
	 * 薄いラッパー。snippet 自体は create/edit のどちらの form/controller を
	 * 見ているか知らなくてよいようにするための間接層（`createExprFieldHandlers`/
	 * `editExprFieldHandlers` 参照）。
	 */
	interface ExpressionCheckFieldHandlers {
		preview: ExpressionCheckResult | null;
		onInput: () => void;
		onCompositionStart: () => void;
		onCompositionEnd: () => void;
		/**
		 * #342 段階C: 式欄の `<textarea>` への参照受け口（`bind:this` の
		 * 関数形 setter）。キャレット位置への挿入（`setRangeText`）に実要素が
		 * 要るため、`preview`/`onInput` と同じくこの間接層を経由して
		 * create/edit のどちらの式欄かを snippet から隠す。
		 */
		bindTextarea: (el: HTMLTextAreaElement | null) => void;
		/**
		 * #342 段階C: 「一覧から挿入」トグルを出すか。広幅でフォームが
		 * 右ペインに出ているときだけ `true`（狭幅の `<Modal>`/`<Drawer>` では
		 * オーバーレイの下のグリッドを触れないので、トグル自体を出さない）。
		 */
		insertToggleVisible: boolean;
		/**
		 * #379 レビュー対応1: トグルを押せるか。表編集モード（`gridEditMode`）中は
		 * BantoGrid が行クリックを `onRowClick` へ流さないので `false`
		 * （表示はしたまま `disabled` にして理由を出す）。
		 */
		insertToggleEnabled: boolean;
		/** #342 段階C: トグルの ON/OFF（`aria-pressed`）。 */
		insertArmed: boolean;
		/** #342 段階C: トグルのクリック。 */
		onToggleInsert: () => void;
		/**
		 * #342 段階B: 式欄のセグメント補完。`onInput`/`onCompositionStart`/
		 * `onCompositionEnd` は段階A のチェックと共用（下の
		 * `createExprFieldHandlers`/`editExprFieldHandlers` が両方を呼ぶ）で、
		 * ここに増やすのはキー操作とキャレット移動の受け口だけ。補完の状態
		 * （開閉・選択中）はページ側の単一インスタンスが持つので、create/edit
		 * どちらのラッパーも同じ関数を返す。
		 */
		onKeydown: (event: KeyboardEvent) => void;
		/** マウスクリック・フォーカス喪失でキャレット文脈が失われたとき。 */
		onCaretLost: () => void;
		/** `aria-activedescendant` に入れる選択中候補の id（閉じていれば `undefined`）。 */
		completionActiveId: string | undefined;
		/**
		 * 補完ポップアップが開いているか。式欄を包む `.expr-field-wrap`
		 * （`role="combobox"`）の `aria-expanded` に入れる（#380 レビュー対応3 -
		 * マークアップ側の doc comment 参照）。
		 */
		completionOpen: boolean;
	}

	function blankForm(): FormState {
		return {
			name: '',
			comment: '',
			collectionGroupId: '',
			address: '',
			dataType: 'f32',
			stringLength: '',
			stringEncoding: 'utf8',
			rawLo: '',
			rawHi: '',
			engLo: '',
			engHi: '',
			unit: '',
			decimals: '0',
			enabled: true,
			writeKind: 'normal',
			tagKind: 'plc',
			expression: '',
			retain: false
		};
	}

	function numOrEmpty(v: number | null): string {
		return v === null ? '' : String(v);
	}

	function formFromTag(t: Tag): FormState {
		return {
			name: t.name,
			comment: t.comment,
			collectionGroupId: String(t.collectionGroupId),
			address: t.address,
			dataType: t.dataType,
			stringLength: numOrEmpty(t.stringLength),
			stringEncoding: t.stringEncoding,
			rawLo: numOrEmpty(t.rawLo),
			rawHi: numOrEmpty(t.rawHi),
			engLo: numOrEmpty(t.engLo),
			engHi: numOrEmpty(t.engHi),
			unit: t.unit ?? '',
			decimals: String(t.decimals),
			enabled: t.enabled,
			writeKind: t.writeKind,
			tagKind: t.tagKind,
			expression: t.expression ?? '',
			retain: t.retain
		};
	}

	/**
	 * T18-1（TAG-UX-C 4点目「差分表示 UI」）: revision 競合パネルの表に出す
	 * フィールドラベル（日本語）。`diffFormRecords`（`#lib/banto/tagConflictDiff.ts`）
	 * 自体は `FormState` のキー名を知らない汎用ヘルパーのため、ラベルマップは
	 * このページ側で持つ。
	 */
	const FIELD_LABELS: Record<string, string> = {
		name: '名前',
		comment: 'コメント',
		collectionGroupId: '収集グループ',
		address: 'アドレス',
		dataType: 'データ型',
		stringLength: '文字列長',
		stringEncoding: '文字コード',
		rawLo: 'RawLo',
		rawHi: 'RawHi',
		engLo: 'EngLo',
		engHi: 'EngHi',
		unit: '単位',
		decimals: '小数桁数',
		enabled: '有効',
		writeKind: '書込みの種類',
		tagKind: 'タグ種別',
		expression: '式（expression）',
		retain: 'retain'
	};

	/**
	 * 差分表示用に `FormState` を plain object へ変換する — `collectionGroupId`
	 * は数値 ID のままだと差分パネルで読みにくいため、グループ名に変換して
	 * 渡す（`diffFormRecords` はキーの意味を知らない汎用比較のため、この
	 * 変換は呼び出し側の責務）。
	 */
	function conflictRecord(form: FormState): Record<string, unknown> {
		return { ...form, collectionGroupId: groupName(Number(form.collectionGroupId)) };
	}

	/** フォームの値を API の本文にする。`writableArea` は {@link formWritableArea}（新規だけが使う）。 */
	function toInput(form: FormState, editing: boolean, writableArea?: boolean): TagInput {
		const traits = writeTraits(form.tagKind, form.collectionGroupId, writableArea);
		return tagFormToInput(form, writeKindTraits(traits, editing));
	}

	/**
	 * T18-2a（TAG-UX-B「保存前に最終外部名 `{connection}.{group}.{tag}`、
	 * 実機／SIM、書き込み許可を固定領域で確認できるようにする」）:
	 * `tagFields` スニペット末尾の「保存前の確認」領域（`.confirm-panel`）
	 * を駆動する3つの薄いラッパー。実際の組み立てロジックは
	 * `#lib/banto/tagFormLayout.ts` の純関数へ切り出してあり、ここは
	 * `groups`/`connections`（このページの `$state`）からフォームの
	 * `collectionGroupId` に対応する接続・グループを引くだけの責務。
	 */
	function connectionForGroupId(id: string): PlcConnection | undefined {
		const gid = Number(id);
		if (!Number.isFinite(gid)) return undefined;
		const group = groups.find((g) => g.id === gid);
		return group ? connections.find((c) => c.id === group.plcConnectionId) : undefined;
	}

	/**
	 * #342 段階A: 式チェック API の `externalName`（この式を保存する予定の
	 * タグの完全名 - 循環参照の判定にだけ使う、`#lib/banto/expressionCheck.ts`
	 * 参照）。接続・グループが未選択、またはタグ名が未入力（前後空白のみ
	 * 含む）の間は組み立てようがないので `null`（サーバー側は省略可 -
	 * その場合は単に循環判定をスキップするだけで安全）。`confirmExternalName`
	 * と違いプレースホルダ（`(未選択)`等）では絶対に埋めない - プレース
	 * ホルダ入りの文字列を実在のタグ名として送ると誤判定になるため。
	 */
	function expressionCheckExternalName(form: FormState): string | null {
		const conn = connectionForGroupId(form.collectionGroupId);
		const group = groups.find((g) => String(g.id) === form.collectionGroupId);
		const name = form.name.trim();
		if (!conn || !group || name === '') return null;
		return buildExternalName(conn.name, group.name, name);
	}

	function confirmExternalName(form: FormState): string {
		const conn = connectionForGroupId(form.collectionGroupId);
		const group = groups.find((g) => String(g.id) === form.collectionGroupId);
		return buildConfirmExternalName({
			connectionName: conn?.name,
			groupName: group?.name,
			tagName: form.name
		});
	}

	function confirmEnvironmentLabel(form: FormState): string {
		return environmentLabel(connectionForGroupId(form.collectionGroupId)?.simulation);
	}

	/**
	 * 編集中のタグの、いちばん新しい内容。開いた後にほかの所で番地やグループの許可が
	 * 変わると開いた時の `tag` は古いので、一覧の値を使う（保存の直後の、まだ読み直して
	 * いない一覧の値には戻さない）。
	 */
	function latestTag(tag: Tag): Tag {
		const listed = tags.find((t) => t.id === tag.id);
		return listed && listed.revision >= tag.revision ? listed : tag;
	}

	/** `tag` は編集中の保存済みのタグ（作成では `undefined` = 印なし）。 */
	function confirmWriteLabel(
		form: FormState,
		tag: Tag | undefined,
		writableArea: boolean | undefined
	): string {
		const group = groups.find((g) => String(g.id) === form.collectionGroupId);
		const latest = tag && latestTag(tag);
		return writePermissionLabel(
			latest && keepsSavedWritable(form, latest)
				? latest.notWritableReason
				: predictedReason(
						group,
						latest?.readOnlyMark === true,
						writeTraits(form.tagKind, form.collectionGroupId, writableArea)
					)
		);
	}

	/** まだ保存していない形の、書込みの可否の見込みに使う種類。 */
	function writeTraits(
		tagKind: TagKind,
		collectionGroupId: string,
		writableArea: boolean | undefined
	): TagWriteTraits {
		const protocol = connectionForGroupId(collectionGroupId)?.protocol;
		return {
			tagKind,
			protocol,
			writableArea,
			driverWritable: driverFor(protocol)?.capabilities.write
		};
	}

	/** `source` の写し（複製・オフセットコピー）で、書けるタグが新しくできるか。 */
	function becomesWritableByCopy(
		source: Tag,
		copy: { collectionGroupId: string; tagKind: TagKind; writableArea: boolean | undefined }
	): boolean {
		return copyBecomesWritable(
			source,
			groups.find((g) => String(g.id) === copy.collectionGroupId),
			writeTraits(copy.tagKind, copy.collectionGroupId, copy.writableArea)
		);
	}

	/**
	 * T18-2a（TAG-UX-G「必須項目、ヒント、エラーを `required` /
	 * `aria-invalid` / `aria-describedby` で関連付け」）: 複数の id
	 * （ヒント span・エラー span）を空白区切りの `aria-describedby` へ
	 * まとめる。`false`/`undefined` は素通りさせて呼び出し側が
	 * 三項演算子を書かずに済むようにする — 対象が無ければ属性自体を
	 * 付けない（`undefined` を返す）。
	 */
	function describedBy(...ids: (string | false | undefined)[]): string | undefined {
		const list = ids.filter((id): id is string => Boolean(id));
		return list.length > 0 ? list.join(' ') : undefined;
	}

	/**
	 * T13-1 (docs/archive/ux-plan.md §4b): 通常登録・行クリック編集・連続登録・
	 * CSVインポートの4フローを1つの Drawer に集約する。旧 `Mode`
	 * （'single' | 'continuous' | 'csv' の表示切替）と旧「選択中タグの
	 * 編集パネル常時表示」を、この `drawerMode` 1つに統合した -
	 * `drawerMode !== null` が Drawer の `open` を駆動する。
	 */
	type DrawerMode = 'create' | 'edit' | 'continuous' | 'struct' | 'csv' | null;
	let drawerMode: DrawerMode = $state(null);

	let groups: CollectionGroup[] = $state([]);
	let connections: PlcConnection[] = $state([]);
	let tags: Tag[] = $state([]);

	/**
	 * T19 S2-c2（UX-40、docs/hub/banto-hub-t19-design.md §3.10）: 削除の取り消し
	 * 猶予中のタグを一覧から隠す。`deferredDelete.pendingIds` に含まれる id は
	 * まだサーバー上には存在する（削除リクエストを遅延させているだけ）が、
	 * 画面上は既に削除済みとして扱う - `filteredTags`/`selectedTags`/
	 * ツリーの件数表示など、タグ一覧から派生する表示はすべてこの
	 * `visibleTags` を経由させる（生の `tags` を直接使わない）。
	 */
	const visibleTags = $derived(tags.filter((t) => !deferredDelete.pendingIds.has(t.id)));

	let loading = $state(false);
	/**
	 * #381 レビュー対応19回目: 一覧（接続/グループ/タグ）を**一度でも読み終えたか**。
	 * `pruneTreeFilter` へ渡す（同ファイルの doc 参照 - 一覧が空かどうかから
	 * 「未ロード」を推測しない。最後の1件を削除した状態と区別が付かないため）。
	 * 失敗（stale 維持）では立てない。
	 */
	let registryLoaded = $state(false);
	/**
	 * T18-1（TAG-UX-C 6点目、docs/hub/banto-hub-desktop-plan.md §9.4）:
	 * 初期読込失敗・再読込失敗を通信エラーとして保持する - `tags` は
	 * 失敗時も直前の内容を残す（stale 維持）。「通信失敗を『タグ0件』と表示しない」
	 * ため、`tags.length === 0` だけでは空とみなさず、この値も併せて見る。
	 * 成功時にのみ `null` に戻す。
	 */
	let loadError = $state<string | null>(null);
	/**
	 * #1199: ほかの所の設定変更の知らせ（`config_changed`）の後、読み直しがまだ成功して
	 * いない間 true（保留・読み直し中・失敗）。その間は一覧の「無効」を当てにしない。
	 * 通し番号は `reload()` を呼ぶ `$effect` の依存にしないよう、状態にしない。
	 */
	let configBehind = $state(false);
	/** `reload()` が成功した回数。書込みの許可の欄は、これが変わると読み直す。 */
	let reloadCount = $state(0);
	let configNoticeSeq = 0;

	/**
	 * T18-3e（docs/hub/banto-hub-t18-design.md「T18-3e BantoGrid セル編集/TSV貼付
	 * の接続」、実装指示「停止中のみ編集可（停止中ロック）」）: BantoGrid の
	 * セル編集/TSV貼付は収集停止中（`collection_state === 'stopped'`）のみ
	 * 許可する。`getHubStatus()`（`GET /api/status`、2026-08-31 オーナー
	 * 決定で `/api/v1/status` から切替 - `hubStatus.ts`参照）は初期ロード時と
	 * 保存直前（`handleSaveGridEdits`）の両方で呼び直す - 収集の開始/停止は
	 * 別画面から行われうるため、このページを開いたまま状態が変わる可能性が
	 * ある。取得に失敗した場合は `hubStatus` を `null` のままにし、
	 * `collectionStopped` は安全側（`false` = 編集不可）にフォールバックする。
	 * #341 レビュー対応2（2026-09-14）: 同じタイミングでロックダウン状態
	 * （`localAdminStatus`）も取り直す - こちらも失敗時は `null` ＝
	 * ロックダウン済み扱い（編集不可）へ倒す。
	 */
	let hubStatus: StatusResponse | null = $state(null);
	const collectionStopped = $derived.by((): boolean => {
		const s = hubStatus;
		return s !== null && s.collection_state === 'stopped';
	});
	/**
	 * #341 レビュー対応2（2026-09-14）: ローカル管理中かどうかを
	 * `localAdminState.serverLocalAdmin`（設定グループの load のたびに読み直す値）ではなく
	 * **サーバーから読み直した値**で判断するための保持先。ロックダウンは
	 * 別のタブ・別の端末からも実行でき、そのときセッション側の値は古い
	 * ままになる。`hubStatus` と同じタイミング（初期ロード時と保存直前）で
	 * 取り直す。`/api/status` には `lockedDown` が無いので
	 * `GET /api/local-admin/status`（未認証で呼べる軽い1本）を使う。
	 * 取得に失敗したら `null` のままにし、`hubStatus` と同じく安全側
	 * （＝ロックダウン済み扱い＝編集不可）へ倒す。
	 */
	let localAdminStatus = $state<LocalAdminStatus | null>(null);

	/**
	 * #341（オーナー決定 2026-09-09、`docs/hub/tag-server-design.md` §4.3）:
	 * 表編集を許すかどうか。**停止中、またはローカル管理中（未ロックダウン）**。
	 * ローカル管理中はサーバー側が収集中の CRUD をそのまま受け付けて無停止で
	 * 反映する（`registry_change_should_queue` は「収集中 かつ ロック
	 * ダウン済み」のときだけ queue する）ので、ここで停止を強いる理由が
	 * 無くなった - ローカル管理は配線を直しながらタグを足す工程そのもの。
	 * ロックダウン後は従来どおり「停止中のみ」に戻る（収集中の保存は 202
	 * で未適用キューに積まれ、`QueuedWhileRunningError` になる）。
	 */
	const gridEditAllowed = $derived(
		collectionStopped || (localAdminStatus !== null && !localAdminStatus.lockedDown)
	);

	async function loadHubStatus(): Promise<void> {
		// #341 レビュー対応2: ロックダウン状態も同じタイミングで取り直す
		// （`localAdminStatus` の doc comment 参照）。失敗時は安全側
		// （編集不可）へ倒すため `null` のままにする。
		try {
			localAdminStatus = await getLocalAdminStatus();
		} catch {
			localAdminStatus = null;
		}
		try {
			hubStatus = await getHubStatus();
		} catch {
			// 通信エラーは安全側（編集不可）にフォールバックするだけで、ここでは
			// トーストを出さない - `tags`/`groups`/`connections` の `reload()` が
			// 既に読込失敗バナーを持っており、これは表編集ロックの参考情報に
			// すぎないため二重にエラーを騒がしくしない。
			hubStatus = null;
		}
	}

	function groupName(id: number): string {
		return groups.find((g) => g.id === id)?.name ?? `#${id}`;
	}

	/**
	 * T6-2: groups の候補をタグ種別で絞り込む — `computed` は `calc` 接続
	 * 配下、`internal` は `mem` 接続配下、`plc` はそのどちらでもない接続配下
	 * のみ（`banto_tags::tag::validate_tag_kind_placement` と同じ規則）。
	 * サーバー側検証の先取りであって、これ自体が正の唯一の判定源ではない。
	 *
	 * S3（docs/hub/banto-hub-external-db-design.md §4.1）追記: `db` は
	 * `protocol === 'postgres'` 接続配下のみ。`plc` 側も postgres 接続配下を
	 * 除外するよう修正した - 修正前は「calc/mem 以外の接続配下すべて」を
	 * `plc` の候補にしていたため、S2 で postgres 接続が使えるようになった
	 * 時点で postgres 配下のグループが誤って `plc` タグの候補に混ざって
	 * いた（`db` タグが実在しなかった S1 まではこの区別が要らなかった）。
	 */
	function groupsFor(kind: TagKind): CollectionGroup[] {
		return groups.filter((g) => {
			const conn = connections.find((c) => c.id === g.plcConnectionId);
			const name = conn?.name;
			if (kind === 'computed') return name === CALC_CONNECTION_NAME;
			if (kind === 'internal') return name === MEM_CONNECTION_NAME;
			if (kind === 'db') return conn !== undefined && isDbSourceConnection(conn);
			return (
				name !== CALC_CONNECTION_NAME &&
				name !== MEM_CONNECTION_NAME &&
				!(conn !== undefined && isDbSourceConnection(conn))
			);
		});
	}

	/**
	 * T18-1（TAG-UX-C 6点目）: 失敗しても `groups`/`connections`/`tags` を
	 * 差し替えない（stale 一覧を維持する） - 一度 `const` の配列に受けて
	 * から全部揃った時点でまとめて代入することで、途中失敗時に一部だけ
	 * 更新されて表示が食い違うことも防ぐ。
	 *
	 * #1255: `skipApplyIf` が応答の後に真なら、結果を当てずに `false` を返す
	 * （ほかの所の変更の知らせからの読み直しで、応答を待つ間に編集が始まったとき。
	 * `groups` を差し替えると URL の正規化が未保存の確認を通らずに対象を移し得る）。
	 */
	async function reload(opts: { skipApplyIf?: () => boolean } = {}): Promise<boolean> {
		loading = true;
		const seenNotice = configNoticeSeq;
		try {
			const [nextGroups, nextConnections, nextTags] = await Promise.all([
				listCollectionGroups(),
				listPlcConnections(),
				listTags()
			]);
			if (opts.skipApplyIf?.()) return false;
			groups = nextGroups;
			connections = nextConnections;
			tags = nextTags;
			registryLoaded = true;
			reloadCount += 1;
			loadError = null;
			configBehind = seenNotice !== configNoticeSeq;
			// 知らせより後に始めた読み直しが済めば、「読み直す」の知らせは要らない。
			if (!configBehind) externalConfigChanged = false;
			// T18-3b: 再取得で消えた（削除された等の）タグの選択を掃除する -
			// 存在しない id を選択集合に残すと、一括操作の対象件数表示や
			// summarizeBulkChange の計算が古い/存在しない行を含んでしまう。
			if (selectedIds.size > 0) {
				const existingIds = new Set(nextTags.map((t) => t.id));
				const next = new Set([...selectedIds].filter((id) => existingIds.has(id)));
				if (next.size !== selectedIds.size) selectedIds = next;
			}
			return true;
		} catch (err) {
			loadError = errorMessage(err);
			toastStore.push('error', loadError);
			return false;
		} finally {
			loading = false;
		}
	}

	/**
	 * 検証（dry run）の `newlyWritable.confirmation` を付けたタグの保存の失敗。見せた内容と今の構成が
	 * 食い違って断られたら、`discardValidation` で検証の結果を捨てて一覧を読み直す。入力は残し、
	 * 自動では送り直さない（利用者がもう一度検証して、内容を見てから保存する）。
	 */
	async function handleTagSaveError(err: unknown, discardValidation?: () => void): Promise<void> {
		const conflict = tagSaveConflictMessage(err);
		toastStore.push('error', conflict ?? errorMessage(err));
		if (conflict === null) return;
		discardValidation?.();
		await reload();
	}

	/**
	 * 1 件の追加・編集と一括の変更は、「保存」を押したら 1 行（か選んだ行）を dry run し、新しく
	 * ほかのアプリから書けるようになるタグがあれば確認を出してから、その確認の値を付けて保存する
	 * （docs/simple-tag-setup-design.md §4.5）。`answer` は確認のボタンの結果を渡す。
	 */
	let writableConfirm = $state.raw<
		(NewlyWritableConfirm & { answer: (save: boolean) => void }) | null
	>(null);

	function confirmNewlyWritable(newlyWritable: NewlyWritable): Promise<boolean> {
		const text = newlyWritableConfirm(newlyWritable.groups);
		if (text === null) return Promise.resolve(true);
		// 保存は `tagSaving` で 1 つずつにしている。それでも重なったら、出ている確認を残して保存しない。
		if (writableConfirm) return Promise.resolve(false);
		return new Promise((resolve) => {
			writableConfirm = {
				...text,
				answer: (save) => {
					writableConfirm = null;
					resolve(save);
				}
			};
		});
	}

	/**
	 * 成功した dry run の `newlyWritable`（サーバーは必ず返す）。確認の値が無いまま保存すると
	 * サーバーが照合しないので、無ければ失敗にする。
	 */
	function newlyWritableOf(result: BatchTagsResult | BatchTagsUpdateResult | null): NewlyWritable {
		if (!result?.newlyWritable?.confirmation)
			throw new Error('保存の前の確認の内容を取得できませんでした');
		return result.newlyWritable;
	}

	/**
	 * 確認をやめた後に、保存を押した所へフォーカスを戻す。保存中はボタンが無効になって
	 * フォーカスを失うので、`ConfirmDialog` だけでは戻らない。
	 */
	async function refocusAfterCancel(opener: Element | null): Promise<void> {
		await tick();
		if (opener instanceof HTMLElement) restoreFocus(opener);
	}

	/**
	 * dry run で断られた変更に添える案内。dry run は保存済みの設定で確かめるので、反映待ちを先に
	 * 適用すれば通ることがある（積む前の検査がサーバーで付ける文と同じ）。反映待ちを見て適用
	 * できるのは管理者だけなので、ほかの利用者には出さない。
	 */
	async function pendingHint(errors: Record<string, string>): Promise<string> {
		const hint = '反映待ちの変更が関わる場合は、先に適用してください。';
		if (!isAdmin(sessionStore.role) || !(errors.configuration || errors.name)) return '';
		if (errors.configuration?.includes(hint)) return '';
		try {
			return (await listPendingChanges()).some((change) => change.state === 'pending') ? hint : '';
		} catch {
			return '';
		}
	}

	async function withPendingHint(errors: Record<string, string>): Promise<Record<string, string>> {
		const hint = await pendingHint(errors);
		return hint ? { ...errors, configuration: (errors.configuration ?? '') + hint } : errors;
	}

	$effect(() => {
		void reload();
		void loadHubStatus();
		void loadDrivers();
	});

	/**
	 * T19 S2-c2（UX-40、docs/hub/banto-hub-t19-design.md §3.10「取り消し猶予中に
	 * タブを閉じるなどして実行されなかった場合…画面遷移・再読込・次の
	 * レジストリ操作の直前には猶予を打ち切って即実行する」）: 画面を離れる
	 * ときは取り消し猶予を打ち切り、遅延させていた削除を確定させる。
	 * コンポーネント破棄（他画面への遷移）は `$effect` のクリーンアップで、
	 * タブを閉じる/リロードは `beforeunload` で拾う - `beforeunload` は
	 * 非同期処理の完了を保証できないので best-effort（間に合わなければ
	 * 削除は行われないだけで、データが失われる側には倒れない）。
	 */
	$effect(() => {
		const handleBeforeUnload = (): void => {
			void deferredDelete.flush();
		};
		window.addEventListener('beforeunload', handleBeforeUnload);
		return () => {
			window.removeEventListener('beforeunload', handleBeforeUnload);
			void deferredDelete.flush();
		};
	});

	// --- create ---
	let createForm = $state(blankForm());
	/**
	 * T18-1（TAG-UX-C 一部）: create Drawer を開いた時点のスナップショット。
	 * `isFormDirty` で `createForm` と比較し、未保存変更の有無を判定する
	 * （リアクティブに参照しないので `$state` は不要 - 開いた時と保存成功
	 * 時にだけ差し替える）。
	 */
	let createBaseline: FormState = blankForm();
	let createErrors: Record<string, string> = $state({});
	let creating = $state(false);

	/**
	 * #342 段階A（docs/hub/tag-server-design.md §4.2「演算タグの式チェック
	 * API」）: create Drawer の式欄（`#tag-expression`、`tagKind === 'computed'`
	 * のときだけ表示）向けのライブチェック結果。`null` は「未実行/クリア
	 * 済み」（式が空、またはまだ一度もチェックが返っていない）。
	 */
	let createExprPreview: ExpressionCheckResult | null = $state(null);
	const createExprController = new ExpressionCheckController({
		run: (expression, externalName) => checkExpression(expression, externalName),
		onResult: (result) => {
			createExprPreview = result;
			// 既存の `errors.expression` スロット（`tagFields` snippet）を
			// 埋める - これまでサーバーから来なかったため実質デッドパス
			// だった（issue #342 の前提食い違い、実装指示参照）。保存時の
			// `errors.configuration` ヒューリスティック表示はそのまま残す。
			if (result && !result.ok && result.error) {
				createErrors = { ...createErrors, expression: result.error.message };
			} else if (createErrors.expression) {
				const { expression: _drop, ...rest } = createErrors;
				createErrors = rest;
			}
		}
	});

	/** Drawer を開き直す・保存確定するたびに呼ぶ - 前回のプレビューを持ち越さない。 */
	function resetCreateExprCheck(): void {
		createExprController.cancel();
		createExprPreview = null;
	}

	/**
	 * `{@render tagFields(createForm, ...)}` 呼び出し側で毎レンダー呼ぶ -
	 * `createExprPreview`（`$state`）を読むのでテンプレート内で呼び出す
	 * ことで依存追跡される（関数自体は非リアクティブだが、呼び出し箇所が
	 * リアクティブなテンプレートの中にある）。
	 */
	function createExprFieldHandlers(): ExpressionCheckFieldHandlers {
		return {
			preview: createExprPreview,
			// #342 段階B: 同じイベントで段階A のチェックと補完の両方を駆動する
			// （補完は `handleExpressionInput` 以下のページ側単一インスタンス）。
			onInput: () => {
				createExprController.scheduleCheck(
					createForm.expression,
					expressionCheckExternalName(createForm)
				);
				handleExpressionInput();
			},
			onCompositionStart: () => {
				createExprController.onCompositionStart();
				handleExpressionCompositionStart();
			},
			onCompositionEnd: () => {
				createExprController.onCompositionEnd(
					createForm.expression,
					expressionCheckExternalName(createForm)
				);
				handleExpressionCompositionEnd();
			},
			onKeydown: handleExpressionKeydown,
			onCaretLost: handleExpressionCaretLost,
			completionActiveId: completionActiveDescendantId,
			completionOpen: completionVisible,
			// #342 段階C（下の「一覧から挿入」節）。create/edit で同じ受け口を
			// 共有できるのは `drawerMode` が常に高々1つで、式欄の `<textarea>`
			// も同時に1つしかマウントされないため。
			bindTextarea: (el) => (exprTextareaEl = el),
			insertToggleVisible: insertToggleAvailable,
			insertToggleEnabled,
			insertArmed,
			onToggleInsert: toggleInsertArmed
		};
	}

	/**
	 * 2026-09-01 オーナー要望「タグ名が空欄のままならアドレスをタグ名として
	 * 使う」: create Drawer 専用の「名前欄をユーザーが直接編集したか」の
	 * 追跡フラグ。`ConnectionDrawer.svelte` の `portTouched` と同じ設計
	 * （`#lib/banto/tagNamePrefill.ts` モジュール doc comment 参照）。
	 *
	 * - `false`（既定）の間だけ、アドレス欄の入力に追従して名前欄を
	 *   プリフィルする（`nextTagNameOnAddressChange`）。
	 * - 名前欄の `oninput` で `true` に固定する（下の `tagFields` snippet
	 *   呼び出しの最終引数）。
	 * - 編集フォーム（`editForm`）は対象外のため、edit 側には対応する
	 *   touched 変数を持たない（`edit` 用の呼び出しは常に no-op を渡す）。
	 *
	 * リセットするタイミング:
	 * - `openCreateDrawer`（新規に空フォームを開く）: `false` に戻す。
	 * - `handleCreate` の「保存して次を追加」（`carryFormForNext` で名前・
	 *   アドレスを空へ戻す）: 次の1件はまた「名前が空」から始まるので
	 *   `false` に戻す。
	 * - `openDuplicateDrawer`（タグ複製）: `buildDuplicateFormValues` が
	 *   既に意味のある複製名（`{元名}_copy` 等）を入れているため、これを
	 *   アドレス入力で上書きされたくない - あえて `true`（＝プリフィル
	 *   対象外）で開始する（`banto-hub-tags-duplicate.spec.ts` の「アドレス
	 *   を入れて登録しても複製名はそのまま」という既存挙動を壊さないための
	 *   判断）。
	 */
	let createNameTouched = $state(false);

	/**
	 * T19 S1-c（UX-33）: create Drawer がツリーで選択中のグループへ
	 * 「確定」した状態（`openCreateDrawer` がツールバー経由で開かれた場合に
	 * `true` にする）かどうか。`true` の間、`tagFields` snippet はタグ種別・
	 * 収集グループの2つの `<select>` を `disabled` にし、対象グループ名を
	 * 明示するメッセージを出す - 「選択されたグループに対して登録する」
	 * （実装指示、docs/hub/banto-hub-t19-design.md UX-33）を、プリセットのみに
	 * 留めず実際に変更不能にすることで満たす。
	 *
	 * `openDuplicateDrawer`（複製）は `false` のまま - 複製元と同じグループに
	 * 限定する理由が無く、従来どおり任意のグループへ複製できる。
	 * 「保存して次を追加」（`handleCreate`）はこの値に触れない - 連続登録と同じ
	 * 対象グループのまま次の1件を続けて登録できることを維持する。
	 */
	let createGroupLocked = $state(false);

	/**
	 * R2b-2d: 開いているフォーム（作成か編集）のアドレスが書き込める領域か
	 * （`POST /api/tags/parse-addresses`）。`undefined` は判定できない（未着・通信の失敗・
	 * 解析できない・`plc` 以外・未入力）で、選択は止めずサーバーに任せる。
	 * 作成では生存信号の選択と確認の表示に、編集では確認の表示だけに使う。
	 * 入力に追従して呼ぶので 300ms 待ち、古い応答は世代番号で捨てる。
	 */
	let formWritableArea = $state<boolean | undefined>(undefined);
	let formWritableAreaSeq = 0;

	/**
	 * T18-3a（docs/hub/banto-hub-t18-design.md「T18-3a タグ複製」、TAG-UX-D
	 * 前半）: 複製元タグ。`openDuplicateDrawer` が set し、Drawer を閉じたら
	 * `closeDrawer` が `null` に戻す。`null` の間は create Drawer は通常の
	 * 新規作成（`openCreateDrawer` 経由）であり、複製元との差分パネルは
	 * 出さない。「保存して次を追加」で複製フォームのまま続けて作成した場合も
	 * （`handleCreate` は `duplicateSource` に触れないため）そのまま複製元
	 * を保持し続ける - 直前の複製に対する差分として引き続き意味がある。
	 */
	let duplicateSource: Tag | null = $state(null);

	/**
	 * T18-3a（受け入れ「保存前に複製元との差分を確認できる」）: 複製元タグ
	 * （`duplicateSource`）と複製後フォーム（`createForm`）のフィールド単位
	 * 差分。`saveEdit` の revision 競合パネルが使っているのと同じ純関数
	 * `diffFormRecords`（`tagConflictDiff.ts`）をそのまま再利用する -
	 * 「サーバー最新 vs ローカル」を「複製元 vs 複製後」に読み替えただけで
	 * 意味は同じ（フィールド単位の value 差分）。`createForm` は `$state` の
	 * ため、入力するたびにこの `$derived` も再計算される（保存前に常に
	 * 最新の差分を確認できる）。
	 */
	const duplicateDiff = $derived.by((): ConflictFieldDiff[] | null => {
		if (drawerMode !== 'create' || !duplicateSource) return null;
		return diffFormRecords(
			conflictRecord(formFromTag(duplicateSource)),
			conflictRecord(createForm),
			FIELD_LABELS
		);
	});

	/**
	 * 追加のフォームで選んだグループの、書込みに使える公開中の経路。取れなければ `null`。
	 * 許可の無いグループでは読まない。
	 */
	let groupWriteRoutes = $state.raw<{ groupId: number; routes: WriteRoute[] } | null>(null);
	const routesGroupId = $derived(
		drawerMode === 'create'
			? groups.find((g) => String(g.id) === createForm.collectionGroupId && g.writable)?.id
			: undefined
	);
	$effect(() => {
		void reloadCount;
		const groupId = routesGroupId;
		if (groupId === undefined) {
			groupWriteRoutes = null;
			return;
		}
		const request = new AbortController();
		getGroupWritePermission(groupId, request.signal).then(
			(info) => {
				if (!request.signal.aborted) groupWriteRoutes = { groupId, routes: info.writeRoutes };
			},
			() => {
				if (!request.signal.aborted) groupWriteRoutes = null;
			}
		);
		return () => request.abort();
	});

	/**
	 * 追加のフォームに出す経路。書けないと分かっているタグでは `undefined`。番地の解析を待つ間
	 * （「未確認」）も出す: 番地を入れてすぐ保存したときに、出してある経路と同じなら確認を
	 * 挟まないため。
	 */
	const createWriteRoutes = $derived.by((): WriteRoute[] | undefined => {
		if (routesGroupId === undefined || groupWriteRoutes?.groupId !== routesGroupId) return;
		const reason = predictedReason(
			groups.find((g) => g.id === routesGroupId),
			false,
			writeTraits(createForm.tagKind, createForm.collectionGroupId, formWritableArea)
		);
		return (reason ?? null) === null ? groupWriteRoutes.routes : undefined;
	});

	const duplicateBecomesWritable = $derived(
		drawerMode === 'create' &&
			duplicateSource !== null &&
			// 番地を入れる前は、写しの可否がまだ決まらない。
			(createForm.tagKind !== 'plc' || createForm.address.trim() !== '') &&
			becomesWritableByCopy(duplicateSource, {
				collectionGroupId: createForm.collectionGroupId,
				tagKind: createForm.tagKind,
				writableArea: formWritableArea
			})
	);

	/**
	 * TAG-P0-2（docs/hub/banto-hub-desktop-plan.md §9.3、2026-08-10 実装メモ）:
	 * バックエンドの preflight（`preflight_transaction` →
	 * `build_config_from`/`build_catalog_from`/`computed::build_plan`、
	 * `apps/banto-hub/core/src/rest.rs::preflight_api_error`）は
	 * アドレス解析・演算式・DAG 検証の失敗を単票フィールドではなく
	 * 常に `field: "configuration"` 1本にまとめて返す - `tagFields` は
	 * 個別フィールドの `errors.xxx` しか描画しないため、このマップに
	 * `configuration` を素通りさせただけではフォームのどこにも出ず、
	 * トーストも出ない（`applyFieldErrors` が返せば呼び出し元は
	 * `toastStore.push` をスキップする）ためサイレント失敗になっていた。
	 * `tagFields` 側に `errors.configuration` の全体エラー表示を追加した
	 * うえで、メッセージに「アドレス」を含む場合はアドレス欄の直下にも
	 * 同じ文言を出す（`errors.address` が未設定のときのみ - 将来
	 * アドレス欄自体のフィールドエラーが返るようになったら上書きしない）。
	 */
	function applyFieldErrors(err: unknown): Record<string, string> | null {
		if (isProviderError(err) && err.body.kind === 'validation') {
			return fieldErrorsFromList(err.body.field_errors);
		}
		return null;
	}

	/**
	 * T18-4c（docs/hub/banto-hub-t18-design.md「T18-4c 確認導線」、
	 * docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-H「新規／変更タグを
	 * 『確認対象』として値・品質・時刻へ1クリックで移動できるようにする」）:
	 * T18-2d の `showMonitorCta`（新規作成専用の真偽値）を一般化し、新規・
	 * 複製・編集・連続登録・CSV 新規/更新取り込み・一括更新のすべての成功
	 * 経路で使う「次はここへ」リンク先に置き換えた。`null` はバナー非表示、
	 * 非 `null` なら `tagsFocusHref()`（`tagOnboarding.ts`）が組み立てた
	 * `/tags?target=…&focus=…` を指す（#1255 段階 ③: タグモニタ `/monitor` を吸収した
	 * ので、同じページの中の遷移。`focus` の行を表で持続的に強調する）。ここから
	 * 直接 SIM 値の good/bad は判定しない（T19 S1-d で撤去した初回チェックリストが
	 * 担っていた判定 - 現在この値を使う画面は無い）。
	 *
	 * **QueuedWhileRunning（収集稼働中の 202 キュー投入）では設定しない**:
	 * 各ハンドラは `createTag`/`updateTag`/`createTagsBatch`/`updateTagsBatch`
	 * の `await` が成功した後（＝ `QueuedWhileRunningError` が投げられず
	 * catch に落ちなかった場合）にのみ `confirmCtaHref` を代入する。202
	 * 応答時は `tagRegistryAdmin.ts::httpRequest` がその `await` 自体を
	 * `QueuedWhileRunningError` として投げ、各ハンドラの `catch` ブロック
	 * （汎用エラートーストへ委ねている箇所）に落ちるため、この代入行へは
	 * 到達しない - 追加の分岐は不要で、既存の try/catch 構造がそのまま
	 * 「キュー投入時は CTA を出さない」を満たす。
	 */
	let confirmCtaHref: string | null = $state(null);

	/**
	 * T18-2c（docs/hub/banto-hub-t18-design.md「T18-2c 登録後分岐と親引継ぎ」、
	 * TAG-UX-2）: create Drawer の主アクションを「保存して次を追加」
	 * （`closeAfterSave = false`）と「保存して閉じる」（`true`）に分ける。
	 * `closeAfterSave` は create フォームの `onsubmit` が
	 * `SubmitEvent.submitter`（どちらのボタンが送信を起こしたか）から
	 * 決める - `submitter` が取れない場合（テキスト入力内での Enter
	 * 実装送信を `submitter` を返さない古いエンジンが処理した場合等）は
	 * `undefined` になり、`submitter?.id === 'create-register-close'` が
	 * 自然に `false`（＝「保存して次を追加」側）へフォールバックする。これは
	 * DOM 上も「保存して次を追加」ボタンを先に置くことで Enter 押下時の既定
	 * ボタンにしている（`banto-hub-tags-form.spec.ts`
	 * 1番の Enter 送信テストが前提にしている「保存後も Drawer が開いたまま」
	 * 挙動と一致させるため）。
	 *
	 * 「保存して閉じる」＝保存成功後に `closeDrawer()`（現状の Drawer
	 * `×`/Esc と同じ後始末）。「保存して次を追加」＝保存成功後も Drawer は
	 * 開いたまま、`carryFormForNext`（`#lib/banto/tagFormCarry.ts`）で
	 * 名前・アドレスだけ空にした次フォームへ差し替える -
	 * タグ種別・収集グループ（「親設定」）を含むそれ以外のフィールドは
	 * すべて直前の入力のまま引き継ぐ（TAG-UX-2「親設定と明示選択した共通値を
	 * 保持」、具体的な選択 UI が設計書に無いため tagFormCarry.ts 冒頭の
	 * コメントに書いた既定にフォールバック）。`createBaseline` も同じ値へ
	 * 差し替えることで、引き継いだ値そのものは dirty 扱いにならない
	 * （名前・アドレスへ次の入力をしたときにだけ dirty になる）。
	 */
	async function handleCreate(closeAfterSave: boolean): Promise<void> {
		if (isDrawerBusy() || tagSaving) return;
		const opener = document.activeElement;
		let canceled = false;
		creating = true;
		createErrors = {};
		resetCreateExprCheck();
		// 途中で入力が変わっても、dry run した内容を保存する。
		const input = toInput(createForm, false, formWritableArea);
		const shown = createWriteRoutes && {
			groupId: input.collectionGroupId,
			routes: createWriteRoutes
		};
		try {
			const checked = await createTagsBatch([input], true);
			if (!checked.ok) {
				createErrors = await withPendingHint(
					fieldErrorsFromList(checked.errors.flatMap((row) => row.fieldErrors))
				);
				return;
			}
			const newlyWritable = newlyWritableOf(checked);
			// フォームに出していたとおりなら、普通の追加で確認を挟まない。
			if (!alreadyShown(newlyWritable.groups, shown)) {
				canceled = !(await confirmNewlyWritable(newlyWritable));
				if (canceled) return;
			}
			const created = await createTag(input, newlyWritable.confirmation);
			toastStore.push('success', '作成しました');
			confirmCtaHref = tagsFocusHref({
				groupId: created.collectionGroupId,
				focus: [externalNameForTag(created)]
			});
			if (closeAfterSave) {
				closeDrawer();
			} else {
				const nextForm = carryFormForNext(createForm);
				createForm = nextForm;
				createBaseline = { ...nextForm };
				createAddressPreflight = blankAddressPreflight();
				// 2026-09-01: 名前・アドレスとも空へ戻る次の1件なので、また
				// 「名前が空」から始まる - プリフィル対象へリセットする。
				createNameTouched = false;
				// フォーム差し替え後の DOM 更新を待ってから、次の論理入力
				// （名前 - 全タグ種別で必須かつ常に空になる唯一のフィールド）
				// へフォーカスを移し、連続入力を続けられるようにする。
				await tick();
				document.getElementById('tag-name')?.focus();
			}
			await reload();
		} catch (err) {
			const fieldErrors = applyFieldErrors(err);
			if (fieldErrors) createErrors = await withPendingHint(fieldErrors);
			else await handleTagSaveError(err);
		} finally {
			creating = false;
			if (canceled) await refocusAfterCancel(opener);
		}
	}

	/**
	 * T18-3b（docs/hub/banto-hub-t18-design.md「T18-3b 一括操作」）: 複数選択
	 * された行の id 集合。BantoGrid（`node_modules/@banto/grid-svelte`）は
	 * 任意セル描画（チェックボックス列等）に対応しておらず、`editable` な
	 * 列を1つでも足すと `onRowClick` の意味が変わってしまう
	 * （編集済みでない列のシングルクリックが編集を開かなくなる - 既存の
	 * 「行クリックで編集パネルを開く」挙動を壊す）ため、選択列は追加せず
	 * `selectionMode`（下）でクリックの意味を「編集を開く」⇔「選択を
	 * 切り替える」で明示的に切り替える方式にした（実装指示の代案(b)）。
	 * 選択中の行は `rowClass`（下の `tagRowClass`）で強調表示する。
	 */
	let selectedIds = $state<Set<number>>(new Set());
	/** T18-3b: 選択モードのON/OFF。OFFへ戻すときは選択も一緒にクリアする（`toggleSelectionMode`）。 */
	let selectionMode = $state(false);

	// --- edit ---
	let selected: Tag | null = $state(null);
	let editForm = $state(blankForm());
	/** T18-1（TAG-UX-C 一部）: `createBaseline` と同じ役割、edit 版。 */
	let editBaseline: FormState = blankForm();
	// 競合を検出して selected が更新されても、フォームを開いたときの型を表示する。
	let editSourceTag = $state.raw<Tag | null>(null);
	let editErrors: Record<string, string> = $state({});
	let saving = $state(false);

	// {@link formWritableArea} を解析する（`createForm`・`editForm` の宣言より後に置く）。
	// 編集で可否に効く欄が保存済みのままなら、サーバーの値を出すので解析しない。
	const areaForm = $derived(
		drawerMode === 'create'
			? createForm
			: drawerMode === 'edit' && selected && !keepsSavedWritable(editForm, latestTag(selected))
				? editForm
				: null
	);
	// 数値の `$derived` にして、一覧の再読み込み（`groups`・`connections` の付け替え）で
	// 下の effect が再実行されないようにする。
	const areaConnectionId = $derived(
		areaForm ? connectionForGroupId(areaForm.collectionGroupId)?.id : undefined
	);

	$effect(() => {
		const seq = ++formWritableAreaSeq;
		// 入力が変わったら、結果が届く前に古い値で決めない。
		formWritableArea = undefined;
		const form = areaForm;
		const connectionId = areaConnectionId;
		if (!form || form.tagKind !== 'plc') return;
		const address = form.address.trim();
		if (address === '' || connectionId === undefined) return;
		const isString = form.dataType === 'string';
		const item: ParseAddressItem = {
			tagKind: form.tagKind,
			address,
			dataType: form.dataType,
			stringLength: isString ? parseOptionalNumber(form.stringLength) : undefined,
			stringEncoding: isString ? form.stringEncoding : undefined
		};
		const timer = setTimeout(() => {
			parseTagAddresses(connectionId, [item]).then(
				([first]) => {
					if (seq !== formWritableAreaSeq) return;
					formWritableArea = first?.ok ? (first.writableArea ?? undefined) : undefined;
				},
				() => {
					// 通信の失敗は判定できない（`undefined` のまま）。
				}
			);
		}, 300);
		return () => clearTimeout(timer);
	});

	/** #342 段階A: `createExprPreview`/`createExprController` の edit Drawer 版。 */
	let editExprPreview: ExpressionCheckResult | null = $state(null);
	const editExprController = new ExpressionCheckController({
		run: (expression, externalName) => checkExpression(expression, externalName),
		onResult: (result) => {
			editExprPreview = result;
			if (result && !result.ok && result.error) {
				editErrors = { ...editErrors, expression: result.error.message };
			} else if (editErrors.expression) {
				const { expression: _drop, ...rest } = editErrors;
				editErrors = rest;
			}
		}
	});

	/** Drawer を開き直す・保存確定するたびに呼ぶ - 前回のプレビューを持ち越さない。 */
	function resetEditExprCheck(): void {
		editExprController.cancel();
		editExprPreview = null;
	}

	/** `createExprFieldHandlers` の edit Drawer 版。 */
	function editExprFieldHandlers(): ExpressionCheckFieldHandlers {
		return {
			preview: editExprPreview,
			// #342 段階B: `createExprFieldHandlers` と同じく、1つのイベントで
			// 段階A のチェックと補完の両方を駆動する。
			onInput: () => {
				editExprController.scheduleCheck(
					editForm.expression,
					expressionCheckExternalName(editForm)
				);
				handleExpressionInput();
			},
			onCompositionStart: () => {
				editExprController.onCompositionStart();
				handleExpressionCompositionStart();
			},
			onCompositionEnd: () => {
				editExprController.onCompositionEnd(
					editForm.expression,
					expressionCheckExternalName(editForm)
				);
				handleExpressionCompositionEnd();
			},
			onKeydown: handleExpressionKeydown,
			onCaretLost: handleExpressionCaretLost,
			completionActiveId: completionActiveDescendantId,
			completionOpen: completionVisible,
			// #342 段階C: `createExprFieldHandlers` と同じ受け口（そちらのコメント参照）。
			bindTextarea: (el) => (exprTextareaEl = el),
			insertToggleVisible: insertToggleAvailable,
			insertToggleEnabled,
			insertArmed,
			onToggleInsert: toggleInsertArmed
		};
	}

	/**
	 * T18-2a（TAG-UX-B「詳細を閉じても値保持・詳細エラー時は自動展開」）:
	 * `tagFields` の2つの `<details class="detail-group">` の開閉状態。
	 * create/edit の Drawer は `{#if drawerMode === 'create'} ...
	 * {:else if drawerMode === 'edit'}` で同時に1つしかマウントされないが、
	 * それぞれ独立した `$state` を持たせる — 共有すると、例えば edit で
	 * 「表示・スケーリング」セクションを開いた状態のまま create Drawer を開いたときに
	 * その開閉状態が漏れてしまう。
	 */
	interface DetailOpenState {
		display: boolean;
		write: boolean;
	}
	function blankDetailOpen(): DetailOpenState {
		return { display: false, write: false };
	}
	let createDetailOpen: DetailOpenState = $state(blankDetailOpen());
	let editDetailOpen: DetailOpenState = $state(blankDetailOpen());

	/**
	 * T18-2b（docs/hub/banto-hub-t18-design.md「T18-2b プロトコル別アドレス補助」、
	 * TAG-UX-6「入力中に共通 preflight を実行する」）: アドレス入力中の
	 * デバウンス dry-run 検証状態。新規バックエンドは作らず、連続登録/CSV
	 * インポートが使っているのと同じ `createTagsBatch(tags, dryRun=true)`
	 * （`POST /api/tags/batch`）を単票1件で呼ぶ。`checkedFor` は最後に検証を
	 * 実行した時点の `toInput(form)` の JSON（`continuousTagsJson`/
	 * `csvTagsJson` の「鮮度」判定と同じ発想 - ただしここでは登録可否の
	 * ゲートには使わず、あくまで参考表示なので `$derived` の fresh 判定までは
	 * 持たない）。`result` が `null` のままなのは「まだ検証していない/
	 * 検証条件を満たさない」と「ネットワークエラーで検証できなかった」の
	 * 両方 - 入力中の補助表示であり、実際の正しさの最終防衛は既存どおり
	 * submit 時の preflight（`applyFieldErrors`）なので、ここで通信エラーを
	 * トーストで騒がしく出したりはしない。
	 */
	interface AddressPreflightState {
		checking: boolean;
		result: BatchTagsResult | null;
	}
	function blankAddressPreflight(): AddressPreflightState {
		return { checking: false, result: null };
	}
	let createAddressPreflight: AddressPreflightState = $state(blankAddressPreflight());
	let editAddressPreflight: AddressPreflightState = $state(blankAddressPreflight());
	let addressPreflightTimer: ReturnType<typeof setTimeout> | undefined;

	/**
	 * S3（docs/hub/banto-hub-external-db-design.md §7 row S3、実装指示4「列を
	 * 取得」ボタン）: `db` タグ登録フォームの「結果列名」候補一覧 -
	 * `POST /api/collection-groups/{id}/describe`（`describeCollectionGroup`）
	 * の応答をそのまま保持する。`AddressPreflightState` と同じ「create/edit
	 * それぞれ独立した状態を持つ」構造 - この Drawer は create/edit 両方が
	 * 同じ `tagFields` snippet を render するため。
	 */
	interface DescribeState {
		loading: boolean;
		columns: DescribeColumn[] | null;
		error: string | null;
	}
	function blankDescribeState(): DescribeState {
		return { loading: false, columns: null, error: null };
	}
	let createDescribeState: DescribeState = $state(blankDescribeState());
	let editDescribeState: DescribeState = $state(blankDescribeState());

	/**
	 * S3: 「列を取得」ボタンの実処理。`groupId` が数値化できない（グループ
	 * 未選択）間は何もしない - ボタン自体は `disabled` にする想定だが、
	 * 二重の防御として関数側でも早期 return する。
	 */
	async function runDescribeGroup(groupId: string, target: 'create' | 'edit'): Promise<void> {
		const id = Number(groupId);
		if (!Number.isFinite(id)) return;
		if (target === 'create') createDescribeState = { ...createDescribeState, loading: true };
		else editDescribeState = { ...editDescribeState, loading: true };
		try {
			const outcome = await describeCollectionGroup(id);
			const next: DescribeState = outcome.ok
				? { loading: false, columns: outcome.columns ?? [], error: null }
				: { loading: false, columns: null, error: outcome.error ?? '列の取得に失敗しました' };
			if (target === 'create') createDescribeState = next;
			else editDescribeState = next;
		} catch (err) {
			const next: DescribeState = { loading: false, columns: null, error: errorMessage(err) };
			if (target === 'create') createDescribeState = next;
			else editDescribeState = next;
		}
	}

	/**
	 * アドレス欄の `oninput` から呼ぶ。名前・収集グループ・アドレスの
	 * いずれかが未入力ならまだ有効なプレビュー対象を作れないので、直前の
	 * 結果を消して何もしない（グループ未選択で protocol が定まらない状態の
	 * dry-run は「configuration」エラーが名前欄の空欄理由で埋まるだけの
	 * ノイズになるため）。400ms のデバウンスはタイプ中の連打で毎打鍵
	 * `/api/tags/batch` を叩かないようにするための単純なタイマー -
	 * 連続登録の「検証」ボタン（明示クリック）と違い、これは自動発火なので
	 * 控えめな間隔にしている。
	 */
	function scheduleAddressPreflight(form: FormState, target: 'create' | 'edit'): void {
		if (addressPreflightTimer !== undefined) clearTimeout(addressPreflightTimer);
		const ready =
			// S3: `db` タグも結果列名（`address`）を preflight で検証する対象に
			// 加える - `plc` と同じ dry-run 経路（`createTagsBatch(...,
			// dryRun=true)`）が `banto_tags` 側の識別子検証・配置規則をそのまま
			// 先取りしてくれる（`toInput` は既に `db` の `address` をそのまま
			// 送るよう対応済み）。
			(form.tagKind === 'plc' || form.tagKind === DB_TAG_KIND) &&
			form.name.trim() !== '' &&
			form.collectionGroupId !== '' &&
			form.address.trim() !== '';
		if (!ready) {
			if (target === 'create') createAddressPreflight = blankAddressPreflight();
			else editAddressPreflight = blankAddressPreflight();
			return;
		}
		addressPreflightTimer = setTimeout(() => void runAddressPreflight(form, target), 400);
	}

	async function runAddressPreflight(form: FormState, target: 'create' | 'edit'): Promise<void> {
		if (target === 'create') createAddressPreflight = { ...createAddressPreflight, checking: true };
		else editAddressPreflight = { ...editAddressPreflight, checking: true };
		let result: BatchTagsResult | null;
		try {
			result = await createTagsBatch(
				[
					toInput(
						form,
						target === 'edit',
						target === 'create' && drawerMode === 'create' ? formWritableArea : undefined
					)
				],
				true
			);
		} catch {
			// 通信エラー等はここでは無視する - このコメント直上の型doc参照。
			result = null;
		}
		const next: AddressPreflightState = { checking: false, result };
		if (target === 'create') createAddressPreflight = next;
		else editAddressPreflight = next;
	}

	/**
	 * これらの `$effect` は該当セクションにエラーが**新たに現れたときだけ
	 * 開く**方向にしか作用しない（強制的に閉じることはしない）— ユーザーが
	 * 手動でセクションを折りたたんだ選択は、次に失敗した送信が
	 * `createErrors`/`editErrors` を丸ごと再代入して effect を再実行させる
	 * まで尊重される（`handleCreate`/`saveEdit` は毎回 `xxxErrors = {}` →
	 * 失敗時に新しいオブジェクトを代入し直すので、この effect はキー入力の
	 * たびにではなく実際の送信試行のたびにしか再実行されない）。
	 */
	$effect(() => {
		if (hasFieldError(createErrors, DISPLAY_SCALING_FIELDS)) createDetailOpen.display = true;
		if (hasFieldError(createErrors, WRITE_SAFETY_FIELDS)) createDetailOpen.write = true;
	});
	$effect(() => {
		if (hasFieldError(editErrors, DISPLAY_SCALING_FIELDS)) editDetailOpen.display = true;
		if (hasFieldError(editErrors, WRITE_SAFETY_FIELDS)) editDetailOpen.write = true;
	});

	/**
	 * T18-1（TAG-UX-C 4点目「差分表示 UI」、docs/hub/banto-hub-desktop-plan.md
	 * §9.4）: revision 競合発生時のフィールド単位差分。`local` は競合検出
	 * 時点の編集フォームのスナップショット（以後の入力とは連動しない）、
	 * `serverForm`/`serverTag` はその時点のサーバー最新値。ユーザーが
	 * 「サーバー最新を採用」/「自分の内容で再保存」のいずれかを選ぶまで
	 * 保持し、パネル表示に使う。
	 */
	type EditConflict = {
		local: FormState;
		serverForm: FormState;
		serverTag: Tag;
		fields: ConflictFieldDiff[];
	};
	let editConflict: EditConflict | null = $state(null);

	function selectTag(t: Tag): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		selected = t;
		editSourceTag = t;
		editForm = formFromTag(t);
		editBaseline = formFromTag(t);
		editErrors = {};
		resetEditExprCheck();
		editConflict = null;
		editAddressPreflight = blankAddressPreflight();
		// S3: 編集対象が変わるたびに「列を取得」の結果もリセットする -
		// 前に開いていたタグと収集グループが違えば候補列も違うため。
		editDescribeState = blankDescribeState();
		// #342 段階C: 「一覧から挿入」の解除はここでは行わない - `drawerMode` と
		// `selected?.id` の変化を追う `$effect`（#379 レビュー対応2）が
		// モード遷移・対象切替をまとめて OFF にする。
		lastTreeMenuNodeEl = null;
		drawerMode = 'edit'; // T13-1: 行クリック編集はドロワーで開く
		return true;
	}

	/**
	 * T18-3b: 選択モードのON/OFF切り替え。OFFへ戻すときは選択集合もクリア
	 * する - 選択モードを抜けたのに一括操作バーだけ残る（選択済みなのに
	 * 何を選んだか画面上でもう分からない）状態を避けるため。
	 *
	 * T18-3e: 表編集モード（`gridEditMode`）とは相互排他 - ONにする前に
	 * 表編集モードが立っていれば、保留中のセル編集を破棄した上で（キャンセル
	 * されたら選択モードへは切り替えない）まず表編集モードを終了する
	 * （実装指示「selectionMode と相互排他」）。
	 */
	function toggleSelectionMode(): void {
		if (!selectionMode && gridEditMode) {
			if (!confirmDiscardPendingCellEdits()) return;
			gridEditMode = false;
		}
		selectionMode = !selectionMode;
		if (!selectionMode) selectedIds = new Set();
	}

	/** T18-3b: 選択モード中の行クリック — 選択のON/OFFを切り替える（`selectTag` の代わりに `onRowClick` へ渡す）。 */
	function toggleSelectRow(t: Tag): void {
		const next = new Set(selectedIds);
		if (next.has(t.id)) next.delete(t.id);
		else next.add(t.id);
		selectedIds = next;
	}

	/**
	 * T18-3b: 選択中の行を BantoGrid の `rowClass` 経由で強調表示する（M14/T9-2
	 * と同じ仕組み、下の CSS 参照）。
	 *
	 * #342 段階C: 「一覧から挿入」が ON の間は、挿入できない行
	 * （自タグ・式で表せない名前・文字列型・循環になる参照の4種類 -
	 * `blockedInsertTargets` の判定と同じ）も淡色にする。色だけに頼らず、
	 * クリックすれば理由のトーストも出る（`insertTagRefIntoExpression`）。
	 * BantoGrid は `class="row {rowClass?.(row) ?? ''}"` と展開するので
	 * 空白区切りで複数クラスを返してよい。
	 */
	function tagRowClass(t: Tag): string | undefined {
		const classes: string[] = [];
		if (selectedIds.has(t.id)) classes.push('tag-row-selected');
		// #1255 段階 ③: `?focus=` の確認対象（持続）と、値・品質が変わった直後の一瞬の強調。
		const externalName = externalNameForTag(t);
		if (focusSet.has(externalName)) classes.push('confirm-target');
		if (valueStream.isFlashing(externalName)) classes.push('value-flash');
		if (insertArmed && insertBlockedReasons.has(t.id)) classes.push('tag-row-insert-blocked');
		return classes.length > 0 ? classes.join(' ') : undefined;
	}

	// --- T18-3e: BantoGrid セル編集/TSV貼付 (docs/hub/banto-hub-t18-design.md
	// 「T18-3e BantoGrid セル編集/TSV貼付の接続」) ---------------------------
	//
	// 「表編集モード」トグル - selectionMode と同型だが、こちらは ON の間
	// `columns`（下の `$derived.by`）へ `enabled`/`unit`/`decimals`
	// の `editable` を付与する。BantoGrid は `editable` を持つ列が1つでも
	// あると単一クリックの `onRowClick` を発火させなくなる仕様
	// （`node_modules/@banto/grid-svelte` の `hasEditableColumns`）ため、OFF
	// の間は `columns` に `editable` キー自体を含めず、既存の単一クリック
	// 編集・複数選択（selectionMode）を厳密に維持する。

	/** T18-3e: 表編集モードのON/OFF。既定 OFF（既存挙動を完全維持）。 */
	let gridEditMode = $state(false);

	/**
	 * 保留中のセル編集（即保存しない - `onCellEdit`/`onRangePaste` はここに
	 * 積むだけ）。「保存」操作時に `buildTagCellEditBatch` へ渡して
	 * `BatchTagUpdateRow[]` を組み立てる。
	 */
	let pendingCellEdits = $state<TagCellEditInput[]>([]);

	/**
	 * 保留編集を id ごとにマージした上書き値 - グリッド表示のローカル上書きに
	 * 使う（`gridDisplayRows` - `filteredTags`/`tags` より後（下の「T13-1:
	 * ツリーフィルタ + 検索」節）で定義している。`filteredTags` に依存する
	 * `$derived` は、TS の TDZ 解析（svelte-check）に引っかからないよう
	 * `filteredTags` 宣言より後ろに置く必要があるため）。
	 */
	const pendingCellOverridesById = $derived(mergeTagCellEdits(pendingCellEdits));

	/** `buildTagCellEditBatch` の結果 - 保存確認パネル・保留バーの件数表示・適用行に使う。 */
	const cellEditBatch = $derived(buildTagCellEditBatch(pendingCellEdits, visibleTags));
	const cellEditRowsJson = $derived(JSON.stringify(cellEditBatch.rows));

	/** 連続登録/CSV/一括操作と同じ「検証済みかどうか」の鮮度追跡（`csvUpdateValidatedFresh` 等と同型）。 */
	let cellEditValidatedRowsJson = $state<string | null>(null);
	let cellEditValidationResult = $state<BatchTagsUpdateResult | null>(null);
	let cellEditValidating = $state(false);
	let cellEditApplying = $state(false);
	/** 保存確認パネル（差分＋preflight結果）の開閉。 */
	let cellEditPanelOpen = $state(false);

	const cellEditValidatedFresh = $derived(
		cellEditBatch.rows.length > 0 &&
			cellEditRowsJson === cellEditValidatedRowsJson &&
			cellEditValidationResult?.ok === true
	);

	/** 保留中のセル編集を全て破棄する（「破棄」ボタン、表編集モードOFF、保存成功後の後始末で共通に使う）。 */
	function discardGridEdits(): void {
		pendingCellEdits = [];
		invalidateCellEditValidation();
	}

	/** 検証の結果を捨てて確認パネルを閉じる。保留中の編集は残す。 */
	function invalidateCellEditValidation(): void {
		cellEditValidationResult = null;
		cellEditValidatedRowsJson = null;
		cellEditPanelOpen = false;
	}

	/** 保留編集が無ければ確認不要で `true`。あれば `window.confirm` で破棄確認する（`confirmDiscardIfNeeded` と同じ流儀）。 */
	function confirmDiscardPendingCellEdits(): boolean {
		if (pendingCellEdits.length === 0) return true;
		if (!window.confirm('保留中のセル編集を破棄します。よろしいですか？')) return false;
		discardGridEdits();
		return true;
	}

	/**
	 * 表編集モードのトグル。ONにするには収集停止中である必要がある
	 * （実装指示「停止中ロック」。#341 以降は「停止中またはローカル管理中」-
	 * `gridEditAllowed` 参照。ボタン自体も `!gridEditAllowed` で
	 * disabled にする - これは二重ガード）。ONにする前に選択モードが
	 * 立っていれば終了する（相互排他、`toggleSelectionMode` と対称）。
	 * OFFにするときは保留編集があれば破棄確認する。
	 */
	function toggleGridEditMode(): void {
		if (!gridEditMode) {
			if (!gridEditAllowed) return;
			if (selectionMode) {
				selectionMode = false;
				selectedIds = new Set();
			}
			gridEditMode = true;
			return;
		}
		if (!confirmDiscardPendingCellEdits()) return;
		gridEditMode = false;
	}

	/**
	 * BantoGrid `onCellEdit`（1セル編集）。BantoGrid の列 `validate` が既に
	 * 不正値を弾いた後にしか呼ばれないため、ここでは保留バッファへ積むだけ
	 * （即保存しない）。`editable` は `gridEditMode && gridEditAllowed` の
	 * ときしか true にならないので、このハンドラ自体は常時登録したままで
	 * 安全（`editable` が false のセルはそもそも edit セッションへ入れない）。
	 */
	async function handleGridCellEdit(edit: CellEdit<Tag>): Promise<void> {
		pendingCellEdits = [
			...pendingCellEdits,
			{ id: Number(edit.rowId), field: edit.field as EditableTagField, value: edit.value }
		];
	}

	/**
	 * BantoGrid `onRangePaste`（TSV貼付、Excel からの貼り付け）。
	 * `edits` は BantoGrid が既に「editable な列のみ・既存行のみ（行は増え
	 * ない）・`validate` 通過済み」に絞り込んだ後の配列 - ここでも保留
	 * バッファへ積むだけでよい。`skipped`（編集不可列・validate 失敗・
	 * アドレス範囲外等でスキップされたセル数）は簡易トーストで知らせる。
	 */
	async function handleGridRangePaste(
		edits: CellEdit<Tag>[],
		info: { skipped: number }
	): Promise<void> {
		if (edits.length > 0) {
			pendingCellEdits = [
				...pendingCellEdits,
				...edits.map((e) => ({
					id: Number(e.rowId),
					field: e.field as EditableTagField,
					value: e.value
				}))
			];
		}
		if (info.skipped > 0) {
			toastStore.push(
				'error',
				`${info.skipped} 件のセルは貼り付けできませんでした（編集不可の列・不正な値など）`
			);
		}
	}

	/**
	 * 「保存」— `buildTagCellEditBatch` で組み立てた行を `updateTagsBatch`
	 * の dry-run（全構成 preflight）にかけ、結果を確認パネルに表示する
	 * （実装指示「保留バッファ→preflight→差分確認→all-or-nothing 適用」）。
	 * 保存直前に収集状態を再確認する - 編集できない状態（ロックダウン済み
	 * かつ稼働中）に切り替わっていれば preflight すら投げず、確認パネルも
	 * 開かない（ロックの最終防波堤）。
	 */
	async function handleSaveGridEdits(): Promise<void> {
		if (cellEditBatch.rows.length === 0) return;
		await loadHubStatus();
		if (!gridEditAllowed) {
			toastStore.push(
				'error',
				'ロックダウン後は収集稼働中に表編集を保存できません。収集を停止してから再度お試しください。'
			);
			return;
		}
		cellEditValidating = true;
		cellEditValidationResult = null;
		try {
			const checkedJson = cellEditRowsJson;
			const result = await updateTagsBatch(cellEditBatch.rows, true);
			if (result.ok) newlyWritableOf(result);
			cellEditValidationResult = result;
			cellEditValidatedRowsJson = checkedJson;
			cellEditPanelOpen = true;
			if (!result.ok) {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateCellEditValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			cellEditValidating = false;
		}
	}

	/** 確認パネルの「閉じる」- 保留バッファは維持したまま、パネルだけ閉じる（続けて編集・再保存できる）。 */
	function cancelCellEditConfirm(): void {
		cellEditPanelOpen = false;
	}

	/**
	 * 確認パネルの「この内容で保存を適用」- `dryRun: false` の本適用
	 * （all-or-nothing）。202（稼働中キュー投入）を含む例外は他の書き込み系
	 * 呼び出しと同じ汎用エラートーストに委ねる（停止中ロックがあるため通常
	 * 到達しないが、最終防波堤として同じ扱いにしておく）。
	 */
	async function handleApplyGridEdits(): Promise<void> {
		if (!cellEditValidatedFresh) return;
		cellEditApplying = true;
		try {
			const result = await updateTagsBatch(
				cellEditBatch.rows,
				false,
				newlyWritableOf(cellEditValidationResult).confirmation
			);
			cellEditValidationResult = result;
			if (result.ok) {
				toastStore.push('success', `${result.count}件のセル編集を保存しました`);
				confirmCtaHref = tagsFocusHref({
					groupId: soleGroupId(cellEditBatch.rows.map((r) => r.collectionGroupId))
				});
				discardGridEdits();
				await reload();
			} else {
				toastStore.push('error', '一部のセルでエラーが発生しました。下の一覧を確認してください。');
			}
		} catch (err) {
			await handleTagSaveError(err, invalidateCellEditValidation);
		} finally {
			cellEditApplying = false;
		}
	}

	/** 保存確認パネルの「変更内容」列 - `formatCsvUpdateDiffs` と同じ「field: from → to」を複数フィールド分カンマ区切りにする表示。 */
	function formatCellEditDiffs(diffs: ConflictFieldDiff[]): string {
		return diffs.map((d) => `${d.label}: ${d.local} → ${d.server}`).join(', ');
	}

	async function saveEdit(): Promise<void> {
		if (!selected || isDrawerBusy() || tagSaving) return;
		const opener = document.activeElement;
		let canceled = false;
		saving = true;
		editErrors = {};
		resetEditExprCheck();
		// 途中で入力が変わっても、dry run した内容を保存する。
		const { id } = selected;
		const input = { ...toInput(editForm, true), expectedRevision: selected.revision };
		try {
			const checked = await updateTagsBatch([{ id, ...input }], true);
			if (!checked.ok) {
				const rowErrors = checked.errors.flatMap((row) => row.fieldErrors);
				// 一括の口は、版の食い違いと消えたタグを行のエラーにする。今の値を読み、差分の
				// 表示（消えていれば 404 の文）にする。
				const stale = rowErrors.find((e) => e.field === 'expectedRevision' || e.field === 'id');
				if (stale) throw new TagRevisionConflictError(stale.message, await getTag(id));
				editErrors = await withPendingHint(fieldErrorsFromList(rowErrors));
				return;
			}
			const newlyWritable = newlyWritableOf(checked);
			canceled = !(await confirmNewlyWritable(newlyWritable));
			if (canceled) return;
			const updated = await updateTag(id, input, newlyWritable.confirmation);
			toastStore.push('success', '更新しました');
			confirmCtaHref = tagsFocusHref({
				groupId: updated.collectionGroupId,
				focus: [externalNameForTag(updated)]
			});
			selected = updated;
			editSourceTag = updated;
			// 保存成功後はサーバーの正規化値を基準に取り直す - 未保存
			// 変更は無くなったので直後の dirty 判定は false になる。
			editForm = formFromTag(updated);
			editBaseline = formFromTag(updated);
			editAddressPreflight = blankAddressPreflight();
			// T18-1（TAG-UX-C 4点目、差分表示 UI）: 競合パネル表示中に
			// フォームを直接編集して再送信（コンフリクトの解決ボタンを経由
			// しない経路）しても保存が成功したら差分パネルは消す - パネルが
			// 参照する `editConflict.local` はもう最新の保存内容ではない。
			editConflict = null;
			await reload();
		} catch (err) {
			// T18-1（docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目、
			// 差分表示 UI）: 他クライアントが先にこのタグを更新済み
			// （revision 不一致）。「黙って上書きしない」の受け入れ基準どおり
			// 成功トーストは出さないが、ローカルの未保存編集はもう破棄しない -
			// `editForm` はユーザーが送ろうとした値のまま残し、
			// `editBaseline` をサーバー最新値に差し替えて dirty のままにする
			// （破棄確認の対象として残す）。フィールド単位の差分は
			// `diffFormRecords` で求めて `editConflict` に保持し、パネル表示
			// に使う。
			if (isTagRevisionConflictError(err)) {
				const local = { ...editForm };
				const serverForm = formFromTag(err.current);
				const fields = diffFormRecords(
					conflictRecord(local),
					conflictRecord(serverForm),
					FIELD_LABELS
				);
				selected = err.current;
				tags = tags.map((t) => (t.id === err.current.id ? err.current : t));
				editBaseline = serverForm;
				editErrors = {};
				editConflict = { local, serverForm, serverTag: err.current, fields };
				toastStore.push('error', err.message);
				return;
			}
			const fieldErrors = applyFieldErrors(err);
			if (fieldErrors) editErrors = await withPendingHint(fieldErrors);
			else await handleTagSaveError(err);
		} finally {
			saving = false;
			if (canceled) await refocusAfterCancel(opener);
		}
	}

	/**
	 * T18-1（TAG-UX-C 4点目、差分表示 UI）: 競合パネルの「サーバー最新を
	 * 採用」— ローカルの未保存編集を捨て、フォームをサーバー最新値に
	 * 揃える（`selected` は競合検出時に既にサーバー最新へ更新済み）。
	 */
	function resolveConflictWithServer(): void {
		if (!editConflict) return;
		editSourceTag = editConflict.serverTag;
		editForm = editConflict.serverForm;
		editBaseline = editConflict.serverForm;
		editConflict = null;
	}

	/**
	 * T18-1（TAG-UX-C 4点目、差分表示 UI）: 競合パネルの「自分の内容で
	 * 再保存」— `editForm` はローカルの編集内容のまま変更せず、`selected`
	 * も既にサーバー最新の revision を指しているため、`saveEdit()` を
	 * そのまま呼び直せば `expectedRevision` が最新値になり保存が通る。
	 */
	async function resolveConflictWithLocal(): Promise<void> {
		if (isDrawerBusy() || tagSaving) return;
		editConflict = null;
		await saveEdit();
	}

	/**
	 * T19 S2-c2（UX-40、docs/hub/banto-hub-t19-design.md §3.10）: 削除の取り消し
	 * 猶予（`UNDO_WINDOW_MS`）を積み、対応する取り消しトーストを出す。
	 * 単票削除・一括削除の両方から呼ぶ共通処理 - 成功/失敗時の文言だけ
	 * 呼び出し元（`handleDelete`/`handleApplyBulk`）ごとに変える。
	 *
	 * レビュー対応（2026-09-03）: `deferredDelete.undo()` は猶予切れ後・
	 * `flush()` による前倒し実行後は何もせず `false` を返す（本当に取り消せた
	 * ときだけ `true`）。取り消しボタンを押した時点で既に本物の削除が実行
	 * 済みなら、`false` を無視して「取り消しました」と出すのは実行結果に
	 * 反する嘘になるので、その場合は代わりに「既に削除済みで取り消せな
	 * かった」ことを伝える info トーストを出す。また、`run` が実際に実行
	 * された瞬間（`onExecuted`/`onError`）に取り消しトースト自体を
	 * `dismiss()` する - 猶予切れ・`flush()` 前倒しのどちらでも、実行後に
	 * 押せない「取り消し」ボタンが画面に残らないようにするため。
	 * トーストは自動では消さない（`durationMs: 0`、banto の `ToastPushOptions`:
	 * 0 は dismiss されるまで残る）。モーダルが開いている間は猶予を止める
	 * （2026-12-02 オーナー決定、banto#1059、`deferredDeleteCore.ts` の
	 * `UNDO_WINDOW_MS` の doc 参照）ので、タイマーで消すと止めている間に
	 * 取り消しボタンだけ無くなる。消すのは実行・失敗（上の `dismiss`）と取り消し
	 * （banto 側が `onAction` の後に dismiss する。二重の dismiss は無害）。
	 */
	function scheduleTagDeletion(options: {
		ids: number[];
		run: () => Promise<void>;
		onExecuted: () => void;
		onError: (err: unknown) => void;
	}): void {
		// トーストの id は文字列（`@banto/ui` の `createToastStore()`、banto #220 段階 3）。
		let undoToastId: string | undefined;
		deferredDelete.schedule({
			ids: options.ids,
			run: options.run,
			onExecuted: () => {
				if (undoToastId !== undefined) toastStore.dismiss(undoToastId);
				options.onExecuted();
			},
			onError: (err) => {
				if (undoToastId !== undefined) toastStore.dismiss(undoToastId);
				options.onError(err);
			}
		});
		undoToastId = toastStore.push('info', `${options.ids.length}件のタグを削除します`, {
			action: {
				label: '取り消し',
				onAction: () => {
					if (deferredDelete.undo()) {
						toastStore.push('success', '削除を取り消しました');
					} else {
						toastStore.push('info', '取り消せませんでした（削除は既に実行済みです）');
					}
				}
			},
			durationMs: 0
		});
	}

	/**
	 * T18-1（TAG-UX-C 5点目、docs/hub/banto-hub-desktop-plan.md §9.4「削除前に
	 * 演算タグ等の参照影響と完全な外部名を表示する」）: `tag` の完全外部名
	 * （`{接続}.{グループ}.{タグ}`）を組み立てる。`groupName`
	 * は表示用のフォールバック（`#${id}`/`undefined`）を持つが、外部名は
	 * 未解決でも `?` で埋めて必ず3セグメントの形にする（通常は起こらない -
	 * `tags`/`groups`/`connections` は同じ `reload()` で一括取得している）。
	 */
	/**
	 * `収集グループ id -> "{接続名}.{グループ名}"`（完全外部名の先頭2セグメント）。
	 *
	 * #380 レビュー対応2: これが無いと {@link externalNameForTag} がタグ1件ごとに
	 * `groups.find` と `connections.find` を回すため、**タグ数 ×（グループ数 +
	 * 接続数）**になる。段階C の除外マップ（`insertBlockedReasons`）は一覧全件に
	 * 対してこれを呼ぶので、基準機規模（1万タグ・500グループ）では補完の3段目を
	 * 開いた瞬間にメインスレッドが止まる（依存グラフの O(V+E) とは別の負荷）。
	 * 一覧が変わったときだけ1回組み、以後の外部名組み立てを O(1) にする。
	 */
	const externalNamePrefixByGroupId = $derived.by((): Map<number, string> => {
		const nameByConnectionId = new Map<number, string>();
		for (const c of connections) nameByConnectionId.set(c.id, c.name);
		const prefixes = new Map<number, string>();
		for (const g of groups) {
			prefixes.set(g.id, `${nameByConnectionId.get(g.plcConnectionId) ?? '?'}.${g.name}`);
		}
		return prefixes;
	});

	/**
	 * 完全外部名（`{接続}.{グループ}.{タグ}`）。組み立て規則はバックエンドの
	 * `hub.rs::build_catalog` と同じ（`tagDeleteImpact.ts::buildExternalName`）。
	 * 引き当ては {@link externalNamePrefixByGroupId} 経由の O(1)。
	 */
	function externalNameForTag(tag: Tag): string {
		const prefix = externalNamePrefixByGroupId.get(tag.collectionGroupId);
		// グループが見つからない（一覧の取得タイミングのずれ）ときの表示は従来どおり。
		if (prefix === undefined) return buildExternalName('?', `#${tag.collectionGroupId}`, tag.name);
		return `${prefix}.${tag.name}`;
	}

	/**
	 * T18-4c: 複数タグの `collectionGroupId` が単一グループに収まっている
	 * かを判定する。単一ならその ID を返し、空・複数グループへ跨る場合は
	 * `null`（`tagsFocusHref({ groupId: null, ... })` は `group` パラメータを
	 * 付けない = 素の `/tags`（絞り込み無し）へのリンクになる - CSV/一括
	 * 操作のように対象が複数グループへ跨りうる経路の CTA で使う）。
	 */
	function soleGroupId(ids: number[]): number | null {
		if (ids.length === 0) return null;
		const first = ids[0];
		return ids.every((id) => id === first) ? first : null;
	}

	/**
	 * T19 S2-c2（UX-40）: 単票削除。`window.confirm`（参照している演算タグの
	 * 列挙込み）はこれまでどおり残す - 取り消しトーストでは代替できない
	 * 情報（削除の影響範囲）を確認 OK の前に必ず見せるため。confirm 通過後は
	 * 即座に削除する代わりに `scheduleTagDeletion` で数秒遅延させる（画面上は
	 * ドロワーを閉じる・選択解除するなど即座に削除済みとして振る舞う - 実際の
	 * `deleteTag` 呼び出しは猶予後、または次のレジストリ操作の直前の
	 * `flush()` で行われる）。
	 */
	function handleDelete(): void {
		if (!selected) return;
		const target = selected;
		const externalName = externalNameForTag(target);
		// 削除対象を参照している演算タグを一覧して確認文言に含める - サーバー側の
		// 削除 preflight（参照切れで失敗）はそのまま正しさの最終バックストップで
		// あり、クライアント側でハードブロックはしない（確認 OK なら従来どおり
		// deleteTag を呼ぶ - サーバーが拒否した場合は既存の error toast で通知）。
		const referencing = findReferencingComputedTags(
			target.id,
			externalName,
			tags,
			groups,
			connections
		);
		if (!window.confirm(formatDeleteConfirmMessage(externalName, referencing))) return;

		selected = null;
		drawerMode = null; // 削除後は編集対象が無いのでドロワーを閉じる
		editConflict = null;
		if (selectedIds.has(target.id)) {
			selectedIds = new Set([...selectedIds].filter((id) => id !== target.id));
		}

		scheduleTagDeletion({
			ids: [target.id],
			run: () => deleteTag(target.id),
			onExecuted: () => {
				toastStore.push('success', '削除しました');
				void reload();
			},
			onError: (err) => {
				toastStore.push('error', errorMessage(err));
				void reload();
			}
		});
	}

	// --- T13-1: Drawer の表示制御 (docs/archive/ux-plan.md §4b) ---------------------
	//
	// `selected`（編集対象、上で宣言済み）と `createForm`/`createErrors`
	// （このあと「連続登録」セクションの前の「create」ブロックで宣言 -
	// 実際には上の「edit」ブロックより前に既に宣言済み）を参照するため、
	// 両方が揃うこの位置に置く。

	const drawerTitle = $derived.by((): string => {
		switch (drawerMode) {
			case 'create':
				return '新規作成';
			case 'edit':
				return selected ? `${selected.name} を編集` : '編集';
			case 'continuous':
				return '連続登録';
			case 'struct':
				return '構造体登録';
			case 'csv':
				return 'CSVインポート';
			default:
				return '';
		}
	});

	// 連続登録・構造体登録・CSVインポートはプレビュー/エラー一覧の
	// テーブルが横に広いため、通常登録・編集より少し広いドロワー幅を使う。
	// #1253 から右ペイン（属性）の幅は利用者が変えて配置ごと保存するので、この値は
	// 狭幅の `<Drawer>` の幅だけに使う（既定の配置の右の幅は `EDIT_PANE_DEFAULT_WIDTH`）。
	const drawerWidth = $derived(
		drawerMode === 'continuous' || drawerMode === 'struct' || drawerMode === 'csv'
			? '640px'
			: '480px'
	);

	/**
	 * #375（2026-09-15 オーナー決定、docs/hub/banto-hub-desktop-plan.md §9.4
	 * TAG-UX-C 追補）: タグの「編集」「連続登録」だけを非モーダルの右ペインへ
	 * 移す。`struct`（構造体展開）と `csv`（CSV 取り込み）は一過性のウィザード
	 * なのでモーダルの `<Drawer>` のまま。
	 *
	 * 狭幅では 480/640px のペインを並べる余地が無いので、従来どおり
	 * オーバーレイの Drawer へフォールバックする。狭幅の判定は従来どおり
	 * ビューポート（`mobileNavStore.isNarrow`、サイドバーのオフキャンバスと
	 * 同じ境界）。部品の既定は枠の幅での判定だが、`narrowOverride` で
	 * ビューポート基準にしている（2026-11-18 オーナー決定、#1182、banto v7.5.0。
	 * 1366×768・125% でツリーと編集ペインを横並びに保つため）。部品が書き出す
	 * `narrow`（`layoutNarrow`）はその結果で、ページはこれを見る。
	 *
	 * 広幅では右ペイン（#1253 から `ThreePaneDock` の右 = 属性）に出す（非モーダルの
	 * まま - 部品は右ペインにフォーカスを移さず、Esc も受けない）。狭幅では部品の
	 * 狭い表示が右を帯へ退かせるが、編集は今までどおりモーダルへ落とす（帯から引き出した
	 * pane は画面の端の一時の窓で、#375・#378・#381 で詰めたモーダルの約束（フォーカスの
	 * 閉じ込め・未保存の確認・誤爆の防止）を持たないため）。`right` の snippet は幅に
	 * よらず常に渡す（出したり消したりすると部品の構造の変更になり、保存した配置を
	 * 照らし直すため）。
	 *
	 * #342 段階C 追補（2026-09-15 オーナー決定）: **新規作成（`create`）も
	 * 同じ型で右ペインへ移す** - 新しい演算タグの式を書く一番多い場面が
	 * 新規作成であり、「一覧から挿入」（下の節）はフォームが非モーダルで
	 * 出ていて初めて成立するため。狭幅のフォールバック先だけは `create`
	 * だけ従来どおり中央モーダル（`<Modal>`、T19 S1-b/UX-31 の判断）で、
	 * `edit`/`continuous` の `<Drawer>` とは分ける（`createInModal`）。
	 */
	const paneCapableMode = $derived(
		drawerMode === 'create' || drawerMode === 'edit' || drawerMode === 'continuous'
	);
	/** 枠（`ThreePaneDock`）が狭い表示か（部品の `bind:narrow`、出力専用）。 */
	let layoutNarrow = $state(false);
	const editPaneOpen = $derived(paneCapableMode && !layoutNarrow);
	/** 狭幅フォールバック（`edit`/`continuous` のみ - `create` は `createInModal`）。 */
	const editInDrawer = $derived(paneCapableMode && drawerMode !== 'create' && layoutNarrow);
	/** 狭幅フォールバック（`create` のみ - 従来どおり中央モーダル）。 */
	const createInModal = $derived(drawerMode === 'create' && layoutNarrow);

	/**
	 * #1253: ドックの枠（`ThreePaneDock`）。`dock` を自分で持ち、部品が「保存してよい配置が
	 * 確定した」と知らせたとき（`onLayoutCommit`、tyaro/banto#791）だけ配置を保存する（banto の
	 * `createDockLayoutStore` を `#lib/dockLayoutStore.ts` が Hub のキーと持ち主で包む。ドラッグの
	 * 途中・広い ⇄ 狭いの切り替えの途中・狭い表示の一時の配置は保存しない）。
	 *
	 * - `treeShown`・`rightShown` は広い表示での左右の表示・非表示（「表示」メニューの
	 *   チェックと同じ 1 か所の状態、部品の `leftOpen`・`rightOpen`）。
	 * - 右（属性）を隠しても編集は閉じない（据え置きなので中身も残る）。式欄も見えなく
	 *   なるので「一覧から挿入」は、右が実際に見えて操作できる間だけ出す（隠す・折りたたむ・
	 *   自動で隠す・タブの裏に回すと解除。`rightPaneOperable`・`insertToggleAvailable`）。
	 *   モードや編集対象が変わったら出し直す（下のモード遷移 `$effect`）。狭い表示で始めた
	 *   編集は、広い表示へ戻ったときに出し直す（その下の `$effect`）。
	 */
	const dock = createDockState();
	let threePane: ReturnType<typeof ThreePaneDock> | undefined = $state();
	const dockLayoutTarget = createThreePaneLayoutTarget(dock, () => {
		const pane = threePane;
		return (
			pane && {
				layoutSnapshot: () => pane.layoutSnapshot(),
				// 保存値を当てている間は、右を自動で畳まない。
				restoreLayout: (saved) => rightCollapse.hold(pane.restoreLayout(saved))
			}
		);
	});
	// 低い画面でログを帯で始める補正は、保存の口が既定を入れた直後・基準を取る直前に当てる
	// （`logBand` は下で作る。呼ばれるのは枠のマウントの後）。
	const dockLayoutStore = createHubDockLayoutStore('tags', {
		target: dockLayoutTarget,
		beforeBaseline: () => logBand.beforeBaseline(),
		onLoadError: () =>
			toastStore.push('error', '配置を読み込めませんでした。今の配置のまま使えます。')
	});
	onDestroy(() => dockLayoutStore.dispose());
	// 配置の保存の報告（`commit`）の答えを `saves` に渡す。別ウィンドウから戻した見張りが「保存された配置に
	// 入った」と分かるまで、出した id の記憶を残すため（banto の `restore` の約束、#1019）。
	const saves = createLayoutSaveWatch();
	// 中間の幅では、編集していない右（属性）を自動で畳む（#1199、`dockRightAutoCollapse.svelte.ts`）。
	// 配置の報告はここを通し、自動で畳んだことを保存しない。
	const rightCollapse = createRightAutoCollapse({
		dock,
		width: () => innerWidth.current ?? 0,
		narrow: () => layoutNarrow,
		editing: () => paneCapableMode,
		commit: (layout, reason: Parameters<typeof dockLayoutStore.commit>[1]) => {
			const outcome = dockLayoutStore.commit(layout, reason);
			saves.track(outcome);
			return outcome;
		}
	});
	const reportLayout: typeof dockLayoutStore.commit = (layout, reason) =>
		rightCollapse.report(layout, reason);

	/**
	 * #1281 PR2: 見張りの窓を OS の別ウィンドウへ（Tauri のシェルだけ。ブラウザでは `onPopOut` が
	 * `undefined` で ⧉ は出ない）。別窓に出せるのは `watch` だけ（`canPopOutPanel`。ほかのパネルは
	 * caps の `popOut: false` で ⧉ を出さない＝`dockCapabilities`、banto v11.1.0）。出すと dock からは
	 * 隠し（`setVisible(false)`）、窓が閉じたら（`banto://panel-closed`、または起動時の `list` で窓が無い）
	 * 既定の場所へ戻す（`dock.show`）。窓にいる間は dock の見張りは画面に出ていないので、`dock.isOnScreen`
	 * に従う購読（`watchStream`）は自然に止まり、二重に購読しない。窓の中の画面は `/panel/watch`。
	 * `connect()` は配置を読み込んだ後（下の `$effect`）。docs/hub/banto-hub-ui-improvement-proposal.md。
	 */
	const watchPopOutContent = { id: 'watch', title: WATCH_PANEL_TITLE };
	const popOut = createAppPanelPopOut<{ id: string; title: string }>({
		storageKey: popOutStorageKey(currentSessionScope().owner),
		detach: async (c) => (await threePane?.setVisible(c.id, false)) === 'applied',
		restore: (id) => {
			const saved = saves.next();
			dock.show(id);
			// 窓にいる間にメインの窓で足した・外した分も、窓で外した分も、戻したときに読み直す。
			if (id === 'watch') void watchStore.load();
			return saved;
		},
		onError: () => toastStore.push('error', '別のウィンドウを開けませんでした。'),
		onListError: () =>
			toastStore.push(
				'error',
				'ウィンドウの状態を確かめられませんでした。見張りは「表示」から開けます。'
			)
	});
	const watchPoppedOut = $derived(popOut.isPoppedOut('watch'));
	/** 別窓に出せないパネルは ⧉ を出さない（`undock` は変えないので、画面の中で浮かせるのは従来どおり）。 */
	const dockCapabilities = (id: string): DockCapabilities | undefined =>
		canPopOutPanel(id) ? undefined : { popOut: false };
	function focusWatchWindow(): void {
		popOut.focus(watchPopOutContent).catch(() => {
			toastStore.push('error', '見張りのウィンドウを前に出せませんでした。');
		});
	}
	let popOutDisconnect: (() => void) | undefined;
	let destroyed = false;
	onDestroy(() => {
		destroyed = true;
		popOutDisconnect?.();
	});
	/** 部品の `onRestore` が知らせた最初の配置の作り方（`fresh`・`default` = 既定で始めた）。 */
	let dockRestoreStatus: string | undefined;
	let treeShown = $state(true);
	let rightShown = $state(true);

	/**
	 * PR #1269 のレビュー（P2）: 右（属性）が**実際に見えていて操作できるか**。部品の
	 * `rightOpen`（= `rightShown`、`dock.panels` の `visible`）は、折りたたんで帯にした・
	 * 自動で隠した（ピン解除）・タブの裏に回ったときも「見えている」に数えるので、式欄へ
	 * 挿入してよいかの判定には使えない。配置（`dock.layout`）から読む:
	 * - 浮かせた窓: 開いていて、タイトルバーへ畳んでいない。
	 * - 自動で隠した帯: 引き出していても操作できるとは数えない（一覧を押すと外の押下で
	 *   戻るため）。
	 * - ドッキング: その region（pane 自身、またはタブの組）が折りたたまれておらず、
	 *   タブの組なら表のタブが右。
	 * 狭い表示（右は帯に退き、編集はモーダル）では常に偽。
	 */
	const rightPaneOperable = $derived(!layoutNarrow && paneOperableIn(dock.layout, 'right'));

	function paneOperableIn(layout: DockLayout, id: string): boolean {
		const win = layout.floating.find((w) => w.id === id);
		if (win) return win.open && win.collapsed !== true;
		if ((layout.autoHidden ?? []).length > 0 && dock.isAutoHidden(id)) return false;
		return dockedOperable(layout.docked, id, null);
	}

	function dockedOperable(node: DockNode | null, id: string, parent: DockNode | null): boolean {
		if (!node) return false;
		if (node.type === 'panel') {
			if (node.id !== id) return false;
			if (node.collapsed === true) return false;
			if (parent?.type === 'tabs') {
				return parent.collapsed !== true && parent.children[parent.activeIndex]?.id === id;
			}
			return true;
		}
		return node.children.some((child) => dockedOperable(child, id, node));
	}
	/**
	 * PR #1269 のレビュー（P2）: 右（属性）を**実際に見えて操作できる**形へ戻す（判定は
	 * `rightPaneOperable` と同じ `paneOperableIn`）。元の作り（`ThreePaneLayout`）が編集を開く・
	 * 対象を替えるたびに `editPaneCollapsed = false` で展開していたのに合わせる。`rightShown` は
	 * 畳んだ・自動で隠した・裏のタブでも真なので、`true` を書いても何も起きない。
	 * - 自動で隠した帯: 引き出す（flyout）のではなく元の場所へ戻す（`dock.restoreAutoHidden`、
	 *   ピンを留めるのと同じ）。引き出しただけだと、一覧の行を押した（別のタグを選ぶ・式欄へ
	 *   挿入する）瞬間に外の押下で帯へ戻り、編集中に一覧を触る流れと合わない。
	 * - 隠した・畳んだ区画・タブの組の裏: 部品の `setVisible`（`DockHost.setPanelVisible` →
	 *   `showPanel`。区画を展開し、裏のタブは `tab-switch` として聞いて表にする）。
	 * - 浮かせた窓をタイトルバーへ畳んでいた: `setVisible` は前面へ出すだけなので、展開する。
	 * 断られた（`refused`・`stale` 等）ら何もしない。狭い表示の間は触らない（編集は Drawer／
	 * Modal）。展開した配置は保存の口がそのまま保存する（利用者が編集を開いた結果）。
	 */
	async function revealRightPane(): Promise<void> {
		const pane = threePane;
		if (!pane || layoutNarrow || paneOperableIn(dock.layout, 'right')) return;
		// 編集のために開くのは「利用者が自分で開いた」に数えない（閉じたらまた畳む）。
		await rightCollapse.hold(showRightPane(pane));
	}

	async function showRightPane(pane: NonNullable<typeof threePane>): Promise<void> {
		if (dock.isAutoHidden('right')) {
			if (dock.flyoutPanel === 'right') dock.closeFlyout();
			if (!dock.restoreAutoHidden('right')) return;
		}
		const outcome = await pane.setVisible('right', true);
		if (outcome !== 'applied' || threePane !== pane || layoutNarrow) return;
		if (dock.isCollapsed('right')) dock.setCollapsed('right', false);
	}

	/** 既定の配置の右（属性）の幅（px）。今までの編集ペインの幅（`drawerWidth` の 480px）。 */
	const EDIT_PANE_DEFAULT_WIDTH = 480;
	/** 狭い表示で、ツリーが帯から引き出されているか（#378 の「開いている」）。 */
	const treeDrawerOpen = $derived(layoutNarrow && dock.flyoutPanel === 'left');
	let treePaneEl: HTMLDivElement | undefined = $state();
	/** 広い表示のツールバーのツリーのトグル（フォーカスの受け皿、`treeToggleElement`）。 */
	let treeToolbarToggleEl: HTMLButtonElement | undefined = $state();
	/** 枠の外側（帯のタブをこのページの枠の中から引く）。 */
	let contentEl: HTMLDivElement | undefined = $state();

	/**
	 * #1253: 下のログのパネル（追加パネル `log`、既定は下の外周。タグモニタと同じ部品と配線）。
	 * 取得と保持はページが持ち、実際に画面に出ている間だけ読む（`dock.isOnScreen`、banto#792）。
	 */
	const logFeed = createLogFeedState();
	onDestroy(() => logFeed.dispose());
	const logPanelOnScreen = $derived(dock.isOnScreen('log'));
	$effect(() => logFeed.setVisible(logPanelOnScreen));
	// 値を見張る窓（#1254）。`initial` は部品の既定（閉じた浮動）。保存値に無い追加パネルは
	// 部品が閉じた浮動で足すので、配置の保存キーの版は上げない。
	const dockPanels = [
		{ id: 'log', title: 'ログ', content: logPanel, initial: { edge: 'bottom' as const } },
		{ id: 'watch', title: '見張り', content: watchPanel }
	];

	const dockMessages = {
		...defaultDockMessages,
		threePaneLeft: () => TREE_PANE_LABEL,
		threePaneCenter: () => 'タグ',
		threePaneRight: () => ATTRIBUTE_PANE_LABEL
	};

	// 低い画面では、部品が作った既定の配置（保存値が無い・既定に戻す）でログを下端の帯で
	// 始める（2026-11-21 オーナー決定、`dockLogBand.svelte.ts`）。
	const logBand = lowScreenLogBand({
		pane: () => threePane,
		dock,
		narrow: () => layoutNarrow,
		target: () => dockLayoutTarget,
		commit: (saved, reason) => reportLayout(saved, reason),
		// 「レイアウトを既定に戻す」で dock が自分で見張りを取り戻すので、別ウィンドウの見張りは閉じる
		// （banto の `closeWindows`。閉じられなかった窓は別ウィンドウのまま）。
		onResetStart: () => {
			const saved = saves.next();
			const endCollapseHold = rightCollapse.begin();
			return (outcome) => {
				if (outcome === 'applied') rightCollapse.forget();
				endCollapseHold();
				if (outcome !== 'applied') return;
				void popOut.closeWindows(['watch'], { saved }).then(({ failed }) => {
					if (failed.length > 0) {
						toastStore.push('error', '見張りのウィンドウを閉じられませんでした。');
					}
				});
			};
		}
	});
	/** 「表示」メニューの項目（左・右・区切り・レイアウトを既定に戻す）。 */
	const viewItems = $derived(
		logBand
			.viewItems(threePane?.viewMenuItems({ resetLayout: 'レイアウトを既定に戻す' }) ?? [])
			// 別ウィンドウへ出した見張りは、dock では隠れていても画面には出ている（チェックを付ける。選ぶと
			// dock には出さず、窓を前に出す。`selectViewItem`）。
			.map((item) =>
				item.id === 'panel:watch' && item.kind === 'checkbox' && watchPoppedOut
					? { ...item, checked: true }
					: item.id === 'panel:right' && item.kind === 'checkbox' && rightCollapse.collapsed
						? { ...item, checked: false, onSelect: () => rightCollapse.open() }
						: item
			)
	);

	// 枠のマウント後に 1 回: 最初に出した配置を保存の口の基準にし（既定で始めたなら、その前に
	// `beforeBaseline` でログを帯にする）、サーバーの保存値（利用者ごと）を読んで当てる。
	// 保存値が無い・使えなければ、口が部品の既定へ戻し、また `beforeBaseline` を通す。
	let dockLayoutAttached = false;
	$effect(() => {
		if (!threePane || dockLayoutAttached) return;
		dockLayoutAttached = true;
		untrack(() => {
			dockLayoutTarget.attach(dockRestoreStatus);
			// 別ウィンドウの見張りを dock へ戻す口は、配置を読み込んだ後に繋ぐ（先に戻すと、後から
			// 当たる保存値に上書きされる。読み込みの失敗でも繋ぐ。`load()` は今の配置を残すだけ）。
			const connectPopOut = (): void => {
				if (!destroyed) popOutDisconnect = popOut.connect();
			};
			const settled = (): void => {
				connectPopOut();
				rightCollapse.loaded();
			};
			void dockLayoutStore.load().then(settled, settled);
		});
	});

	/**
	 * 「表示」メニューの項目を選ぶ。狭い表示でツリーを引き出したときは、フォーカスをツリーへ
	 * 入れる（帯のタブで開いたときと同じ。Esc で閉じられるように）。メニューが閉じて
	 * フォーカスをトリガーへ戻した後に移すため、描画を 1 回待つ。狭い表示ではパネルの項目を
	 * チェックではなく「開く」操作として出す（タグモニタと同じ）。
	 */
	function selectViewItem(item: { id: string; onSelect: () => void }): void {
		if (item.id === 'panel:watch' && watchPoppedOut) {
			focusWatchWindow();
			return;
		}
		item.onSelect();
		if (!layoutNarrow) return;
		const id = item.id === 'panel:left' ? 'left' : item.id === 'panel:right' ? 'right' : null;
		if (id === null) return;
		// PR #1269 のレビュー（P2）: 右（属性）も同じ形でフォーカスを pane の中へ入れる
		// （帯のタブで開いたときと同じ `.body`）。入れないとフォーカスは「表示」に戻り、
		// 引き出した pane の中の Esc が届かない。隠していた pane は部品が配置を替えてから
		// 引き出すので、引き出されるまで数フレーム待つ。
		void tick().then(() => focusFlyoutWhenOpen(id, 10));
	}

	function focusFlyoutWhenOpen(id: 'left' | 'right', framesLeft: number): void {
		requestAnimationFrame(() => {
			if (!layoutNarrow) return;
			if (dock.flyoutPanel !== id) {
				if (framesLeft > 0) focusFlyoutWhenOpen(id, framesLeft - 1);
				return;
			}
			const target =
				id === 'left'
					? (treePaneEl?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]') ??
						treePaneEl?.querySelector<HTMLElement>('[role="tree"]'))
					: contentEl?.querySelector<HTMLElement>('[data-dock-flyout="right"] .body');
			target?.focus();
		});
	}

	// --- #342 段階C: 一覧から式欄への click-to-insert ------------------------
	//
	// issue #342 C の原案は「`ConnectionTree` でタグをクリックして挿入」
	// だったが、`ConnectionTree` は接続→収集グループの2階層でタグを出さない
	// 設計（T18-6c、`ConnectionTree.svelte` 冒頭 doc）であり、#375 で編集
	// フォームが非モーダルになってグリッドをそのまま触れるようになった。
	// そこで**ツリーの3階層化はせず、中央グリッドの行クリックで完全名を
	// 挿入する**（2026-09-15 オーナー決定、docs/hub/tag-server-design.md §4.2）。

	/**
	 * 式欄（`#tag-expression`）の `<textarea>` 実体。キャレット位置への挿入
	 * （`setRangeText`）に要る。`tagFields` snippet から
	 * `ExpressionCheckFieldHandlers.bindTextarea` 経由で入る。
	 */
	let exprTextareaEl: HTMLTextAreaElement | null = $state(null);

	/** 「一覧から挿入」トグルの ON/OFF。ON の間だけ行クリックの意味が変わる。 */
	let insertArmed = $state(false);

	/**
	 * トグルを出してよいか＝「式欄が非モーダルのペインに出ている」かどうか。
	 * 狭幅（`<Modal>`/`<Drawer>`）ではオーバーレイの下のグリッドを触れない
	 * ので出さない。`tagKind` が `computed` でなければ式欄自体が無い。
	 *
	 * #379 レビュー対応1: **表編集モード（`gridEditMode`）とは相互排他**。
	 * BantoGrid の `handleCellClick` は `if (!hasEditableColumns)
	 * onRowClick?.(row)`（`node_modules/@banto/grid-svelte/src/BantoGrid.svelte`）
	 * で、`editable` を持つ列が1つでもある間はシングルクリックが
	 * `onRowClick` に届かない - 表編集中にトグルだけ ON にできると、押せる
	 * のに何も起きない状態になる。**表編集モードを勝手に OFF にはしない**
	 * （未保存セル編集の破棄確認 `confirmDiscardPendingCellEdits` を迂回
	 * させないため、`toggleSelectionMode` のような ON への巻き取りはしない）
	 * - トグル側を `disabled` にして理由を添えるだけにする。
	 *
	 * #379 レビュー対応（4回目）: **複数選択モード（`selectionMode`）とも
	 * 相互排他**。挿入 ON のまま「複数選択」を押せてしまうと、UI は
	 * 「複数選択を終了」を出しているのに `onRowClick` の分岐は
	 * `insertArmed` が最優先なので行を1つも選べない、という不整合になる。
	 * 表編集モードと同じ方式で `disabled` にするだけで、**選択モードを
	 * 勝手に終了はしない**（選択集合を黙って捨てないため）。
	 */
	const insertToggleAvailable = $derived(
		canWrite &&
			editPaneOpen &&
			rightPaneOperable &&
			((drawerMode === 'create' && createForm.tagKind === 'computed') ||
				(drawerMode === 'edit' && selected !== null && editForm.tagKind === 'computed'))
	);
	/** #379 レビュー対応: 表示はするが押せない状態（表編集モード中・複数選択モード中）。 */
	const insertToggleEnabled = $derived(insertToggleAvailable && !gridEditMode && !selectionMode);

	function toggleInsertArmed(): void {
		if (!insertToggleEnabled) return;
		insertArmed = !insertArmed;
	}

	/**
	 * トグルが自動で OFF になる条件のうち「ペインを閉じた・畳んだ」「`tagKind` が
	 * `computed` 以外に変わった」「別モードの Drawer を開いた」「狭幅へ
	 * リサイズした」「表編集モード・複数選択モードへ入った」をまとめて拾う（「編集対象が
	 * 変わった」は下のモード遷移 `$effect`、「Esc」はその下の keydown）。
	 */
	$effect(() => {
		if (!insertToggleEnabled) insertArmed = false;
	});

	/**
	 * #379 レビュー対応2: **モード遷移では必ず OFF にする**。`drawerMode` と
	 * 編集対象（`selected?.id`）の変化だけを依存に取り、変わったら
	 * `untrack` で `insertArmed` を落とす（`insertArmed` を依存に入れないので
	 * トグル操作そのものでは再実行されない）。
	 *
	 * 上の `insertToggleEnabled` の `$effect` だけでは不足する: 編集ペインで
	 * ON のまま「新規登録」「このタグを複製」を押すと `drawerMode` は
	 * `'create'` へ移るが、`calc` 配下グループ由来で `tagKind` が `computed`
	 * なら `insertToggleEnabled` は true のままで ON が残ってしまう（別タグへ
	 * 切り替える `selectTag` も同様）。**モード遷移の OFF は個別の
	 * `openXxxDrawer` に散らさず、必ずここ1箇所で落とす。**
	 *
	 * #380 レビュー対応2: **#342 段階B のセグメント補完のリセットもここに
	 * 相乗りさせる**（新しい `$effect` を増やさない）。補完の状態
	 * （`completionOpen`/`completionContext`）はページ直下にあるので、ペインを
	 * 閉じる・モードが変わる・編集対象が変わるといった**プログラム的な閉じ方**
	 * では式欄に `blur` が飛ばず、古い候補が古いキャレット位置に残って
	 * 「もう存在しないフォームに対して確定できる」状態になりうる。
	 * `drawerMode`/`selected?.id` はそのすべての遷移で必ず動くので、ここで
	 * 一緒に閉じれば個別の `openXxxDrawer`/`closeDrawer` に散らさずに済む。
	 */
	$effect(() => {
		// 依存として読むのはこの2つだけ（`void` は値を捨てる意図の明示 -
		// 素の式文は ESLint `@typescript-eslint/no-unused-expressions` に
		// 引っかかる）。
		void drawerMode;
		void selected?.id;
		untrack(() => {
			insertArmed = false;
			dismissCompletion();
			// #1253: 右（属性）を隠す・畳む・自動で隠す・裏のタブにしていたら、編集を開いた・
			// 対象が変わったときに見える形へ戻す（`revealRightPane`）。狭い表示では編集は
			// モーダルなので触らない。
			if (paneCapableMode && !layoutNarrow) void revealRightPane();
		});
	});

	/**
	 * PR #1269 のレビュー（P2）: 狭い表示で（Drawer／Modal から）始めた編集・新規作成は、
	 * 広い表示へ戻ったときにも見えるようにする。広い表示で先に右（属性）を隠していると、
	 * 部品は隠した広い配置へ戻すので、上のモード遷移の `$effect`（モードと編集対象だけを
	 * 見る）では出し直されない。狭い → 広いへ切り替わった時点（部品が切り替えを確定して
	 * `narrow` を書き出し、`rightOpen` を広い配置から書き直した後）に、編集中なら出す。
	 * 部品の切り替えの確定を待つ必要は無い（`layoutNarrow` が偽になるのは確定の後）。
	 */
	let narrowSeen = false;
	$effect(() => {
		const narrowNow = layoutNarrow;
		untrack(() => {
			if (narrowSeen && !narrowNow && paneCapableMode) void revealRightPane();
			narrowSeen = narrowNow;
		});
	});

	/**
	 * #380 レビュー対応2（もう1つの経路）: **式欄そのものが消えたら補完も閉じる**。
	 * `tagKind` を `computed` 以外へ変えた・収集グループを非 virtual なものへ
	 * 変えた等では `drawerMode` も `selected?.id` も動かないので、上の
	 * モード遷移 `$effect` では拾えない（`expressionFieldVisible` は関数表の
	 * 遅延取得と同じ条件 - その doc comment 参照）。
	 */
	$effect(() => {
		if (!expressionFieldVisible) untrack(() => dismissCompletion());
	});

	/**
	 * Esc でトグルを解除する（**ペインは閉じない** - #375 で「ペインは Esc を
	 * 受けない」と決めた枠に収まる、ペイン内で開いた状態を1つ閉じるだけの
	 * 扱い）。ON の間だけリスナーを張る。
	 */
	$effect(() => {
		if (!insertArmed) return;
		const onKeydown = (e: KeyboardEvent): void => {
			// #342 段階B（Esc の優先順位）: セグメント補完のポップアップが開いて
			// いる間の Esc は**ポップアップだけ**を閉じ、このトグルは ON のまま
			// にする。式欄側の `handleExpressionKeydown` が `stopPropagation` する
			// のでこの window リスナーには届かないはずだが、経路（イベント委譲・
			// 式欄外での Esc）に依存しないようここでも明示的に条件にする。
			if (completionOpen) return;
			// #378: 狭幅で退避したツリーが開いている間の Esc も**ツリーだけ**を
			// 閉じ、このトグルは ON のままにする（部品の引き出した pane が keydown で
			// `preventDefault` するので `defaultPrevented` でも止まるが、補完と同じく
			// 経路に依存しないようここでも条件にする二重の担保）。
			// **狭幅も条件にする**（#381 レビュー対応A）: `treeDrawerOpen` は狭い表示の
			// ときだけ真になる。
			if (treeDrawerOpen) return;
			// #381 レビュー対応10回目（層の約束・項目2、`@banto/ui` の `layering.ts`）:
			// **ページ側の window Esc ハンドラも上位層があれば譲る。** このトグルは
			// 広幅の右ペイン（層としては本文と同じ最下層）に属するので、Drawer/
			// Modal・コマンドパレット・コンテキストメニューが出ているあいだの Esc を
			// 食べてはいけない。`defaultPrevented` だけでは足りない - window
			// リスナーは登録順に走り、**先に ON にしたこちらが後から開いた
			// パレットより先**に実行される。
			if (e.defaultPrevented || hasVisibleLayerAbove()) return;
			if (e.key === 'Escape') insertArmed = false;
		};
		window.addEventListener('keydown', onKeydown);
		return () => window.removeEventListener('keydown', onKeydown);
	});

	/**
	 * 挿入先が自タグになるのは編集のときだけ（新規作成のタグはまだ
	 * 存在しないので自タグ・循環の判定対象が無い）。
	 *
	 * `$derived(...)` ではなく `$derived.by(() => ...)` なのは、素の式だと
	 * TS の制御フロー解析が `selected` を宣言時の初期値（`null`）へ絞り込んで
	 * しまい `selected?.id` が `never` になるため（`drawerTitle` の
	 * `$derived.by` と同じ回避）。
	 */
	const insertSelfId = $derived.by((): number | null =>
		drawerMode === 'edit' ? (selected?.id ?? null) : null
	);

	/**
	 * 挿入をブロックする行（`id -> 理由`）。判定は純関数
	 * `blockedInsertTargets`（`#lib/banto/expressionInsert.ts`、**正は段階A
	 * のサーバチェック**）。段階C の「一覧から挿入」（淡色行・理由トースト）と
	 * 段階B のセグメント補完（候補から除外）が**同じ1つの derived を共有する**。
	 *
	 * **依存は `tags` と `insertSelfId` だけ。UI の状態（`insertArmed`・
	 * `completionContext` 等）を依存に加えないこと**（#380 レビュー対応3）:
	 * `$derived` は**読まれたときだけ計算され、依存が変わらなければキャッシュを
	 * 返す**ので、
	 *
	 * - トグルが OFF の間は `tagRowClass` が `insertArmed &&` を先に見るため
	 *   そもそも読まれない（＝グラフを組まない）、
	 * - 補完は第3セグメント（タグ候補）のときだけ読むため、接続・グループの
	 *   補完ではグラフを組まない、
	 * - 第3セグメントで1文字ずつ打っても `tags` は変わらないのでキャッシュが
	 *   返る（打鍵ごとに O(V+E) を回さない）、
	 *
	 * という性質が自動的に得られる。以前は UI 状態を依存に入れていたため、
	 * 3セグメント目の打鍵ごとに全カタログ規模の依存グラフを組み直していた。
	 *
	 * #379 レビュー対応: 依存グラフは `visibleTags` ではなく**生の `tags`
	 * （サーバー全件）**から組む。削除猶予中（`deferredDelete.pendingIds`）の
	 * タグは画面から消えていても**サーバー上にはまだ存在する**ので、それを
	 * 中継する循環を見落とすと「挿入できたのにサーバーが `cycle` で拒否する」
	 * ことになり、UI の理由表示が嘘になる。`visibleTags` の doc「タグ一覧から
	 * 派生する表示はすべて `visibleTags` を経由させる」は**表示**についての
	 * 規則で、ここは表示ではなく判定なので矛盾しない - 実際に淡色化されるのは
	 * グリッドに出ている行（= `visibleTags`）だけで、猶予中の行の id が
	 * この Map に入っていても描画には現れない。
	 */
	const insertBlockedReasons = $derived.by((): Map<number, string> => {
		const candidates: InsertCandidateTag[] = tags.map((t) => ({
			id: t.id,
			dataType: t.dataType,
			tagKind: t.tagKind,
			expression: t.expression,
			externalName: externalNameForTag(t)
		}));
		return blockedInsertTargets(candidates, insertSelfId);
	});

	/**
	 * トグル ON 中の行クリック。**編集対象は切り替えない**（`selectTag` を
	 * 呼ばない＝未保存確認も出ない）。
	 *
	 * 挿入は `setRangeText` + `input` イベントの再送で行う - `bind:value` の
	 * 値を直接書き換えるだけだとキャレットが末尾へ飛び、段階Aの
	 * `ExpressionCheckController`（`oninput` 駆動の debounce チェック）も
	 * 走らない。前後の空白補完はしない（演算子はユーザーが打つ）。
	 */
	/**
	 * PR #1269 のレビュー（P2）: 挿入 ON の行クリック。押した時点でも式欄が実際に見えて
	 * 操作できるかを確かめ（`insertToggleEnabled` は配置から読んだ判定、加えて式欄の要素
	 * そのものが描かれているか）、見えなければ挿入を解除して通常の選択として扱う
	 * （見えない式欄へ黙って挿入しない）。
	 */
	function handleInsertRowClick(t: Tag): void {
		if (insertToggleEnabled && expressionTextareaShown()) {
			insertTagRefIntoExpression(t);
			return;
		}
		insertArmed = false;
		if (selectionMode) toggleSelectRow(t);
		else selectTag(t);
	}

	/** 式欄の `<textarea>` が画面に描かれているか（`hidden`・`display: none` の祖先が無いか）。 */
	function expressionTextareaShown(): boolean {
		const el = exprTextareaEl;
		if (!el || !el.isConnected) return false;
		// jsdom などで `checkVisibility` が無いときは、配置の判定（`insertToggleEnabled`）に任せる。
		if (typeof el.checkVisibility !== 'function') return true;
		return el.checkVisibility({ visibilityProperty: true });
	}

	function insertTagRefIntoExpression(t: Tag): void {
		const reason = insertBlockedReasons.get(t.id);
		if (reason !== undefined) {
			toastStore.push('info', reason);
			return;
		}
		const el = exprTextareaEl;
		if (!el) return;
		const name = externalNameForTag(t);
		// 行クリックでフォーカスはグリッドへ移っているが、`selectionStart`/
		// `selectionEnd` は textarea 側に保持されたままなので、そこへ挿入して
		// からフォーカスを式欄へ戻す（受け入れ条件「キャレット位置に挿入・
		// フォーカスは式欄に残る」）。
		const start = el.selectionStart ?? el.value.length;
		const end = el.selectionEnd ?? start;
		el.setRangeText(name, start, end, 'end');
		// #342 段階B / #380 レビュー対応12: **合成 `input` を投げる前に**補完を
		// 「次の実打鍵まで開かない」状態にしておく。挿入した参照は既に完成して
		// いるので補完を出す意味が無いうえ、ここで門を立てておかないと、初回の
		// 関数表要求が後から解決したときにその `refreshCompletion()` が
		// （もう `focus()` 済みの）完成済み参照に対してポップアップを開き、次の
		// 打鍵を奪う。`focus()` の後に立てると `input` の処理順で漏れるので**前**。
		// `handleExpressionInput` が門を降ろすのは「式欄にフォーカスがある実打鍵」
		// のときだけなので、この時点（フォーカスはグリッド側）では降りない。
		dismissCompletion();
		// `bind:value` の更新と `oninput`（段階Aのチェック）の両方を発火させる。
		el.dispatchEvent(new Event('input', { bubbles: true }));
		el.focus();
	}

	// --- #342 段階B: 式欄のセグメント補完 -------------------------------------
	//
	// 判定そのもの（何を補完するか・候補・除外）は純関数
	// `#lib/banto/expressionCompletion.ts`、描画は
	// `#lib/components/CompletionPopup.svelte`。ここにあるのは「式欄の DOM と
	// それらを繋ぐ配線」だけ。段階A の `.expr-mirror`（キャレット座標）、
	// 段階C の `blockedInsertTargets`（除外）と `setRangeText` + input 再送
	// （挿入）を**そのまま再利用する**（作り直さない）。

	/**
	 * 組み込み関数表（`GET /api/tags/expression/functions`）。**正は Rust の
	 * `banto_expr::BUILTIN_FUNCTIONS`** で、ここは受け取って渡すだけ。
	 * 取得に失敗しても空のままにして**タグ候補だけで補完を動かす**
	 * （補完全体を壊さない）。
	 */
	let expressionFunctions: ExpressionFunction[] = $state([]);
	/**
	 * 取得に**成功**したか。成功したら以後は取り直さない（内容は静的）。
	 * `$state` なのは下の `$effect` が依存として読むため。
	 */
	let expressionFunctionsLoaded = $state(false);
	/**
	 * いまの世代で要求を出したか（成功・失敗の別を問わない）。**同じ表示状態の
	 * まま即再要求して無限ループにならないための門**で、式欄がいったん消えた
	 * ときに「まだ取れていなければ」戻す（＝「次に式欄を開いたら取り直す」）。
	 */
	let expressionFunctionsRequested = $state(false);
	/**
	 * 関数表の要求の**世代**（#380 レビュー対応12）。**式欄が消えるたびに進め、
	 * 応答は自分の世代がいまの世代と一致するときだけ反映する**（古い応答は成功も
	 * 失敗も捨てる）。
	 *
	 * これが無いと、初回の要求が**まだ飛んでいる最中に**フォームを閉じて即座に
	 * 開き直したとき、古い要求の reject が**いま表示中のフォーム**に対する失敗
	 * として記録され、もう一度閉じて開くまで関数候補が出なくなる。リアクティブに
	 * 読まないので素の変数でよい。
	 */
	let expressionFunctionsGeneration = 0;

	/** 式欄が出ているか（＝関数表を取りに行ってよいか）。 */
	const expressionFieldVisible = $derived(
		(drawerMode === 'create' && createForm.tagKind === 'computed') ||
			(drawerMode === 'edit' && selected !== null && editForm.tagKind === 'computed')
	);

	/**
	 * 関数表はページ読み込み時ではなく**式欄を最初に開いたとき**に1回だけ
	 * 取得する（演算タグを触らないユーザーには無駄な往復になるため）。以後は
	 * キャッシュしたまま - 内容は静的（サーバー側で DB も設定も読まない）。
	 */
	$effect(() => {
		if (!expressionFieldVisible) {
			// 式欄が消えたら**世代を進める** - 飛んでいる最中の要求の応答（成功も
			// 失敗も）を、次に開いたフォームへ持ち込ませない（#380 レビュー対応12。
			// `expressionFunctionsGeneration` の doc comment 参照）。素の変数なので
			// この代入は effect を再実行させない。
			expressionFunctionsGeneration += 1;
			// **まだ取れていない**（失敗した／飛んでいる最中）なら門を戻して、次に
			// 開いたときに出し直せるようにする。**取れているなら戻さない** -
			// 戻すと computed フォームを閉じて開くたびに静的な関数表を取り直す
			// （#380 レビュー対応10）。
			if (expressionFunctionsRequested && !expressionFunctionsLoaded) {
				expressionFunctionsRequested = false;
			}
			return;
		}
		if (expressionFunctionsLoaded || expressionFunctionsRequested) return;
		expressionFunctionsRequested = true;
		const generation = expressionFunctionsGeneration;
		void fetchExpressionFunctions()
			.then((list) => {
				// 古い世代（この要求の最中に式欄が閉じた）の応答は捨てる。
				if (generation !== expressionFunctionsGeneration) return;
				expressionFunctions = list;
				expressionFunctionsLoaded = true;
				// #380 レビュー対応2: 取得が補完より後に解決したときの取りこぼしを
				// 防ぐ。2文字打った時点で関数表が空だと候補0件でポップアップが
				// 閉じてしまい、その後フェッチが解決しても何も再計算されない
				// （次の打鍵か手動トリガーまで関数候補が出ない）。`force` を付けない
				// ので、閉じていた場合は「2文字以上の前方一致」等の通常の開く条件を
				// 満たすときだけ開き、明示的に閉じた後（`completionDismissed`）や
				// 式欄にフォーカスが無いときは `refreshCompletion` 側の門で止まる。
				refreshCompletion();
			})
			.catch(() => {
				// 権限不足・ネットワーク断でも補完は壊さない（関数候補が出ないだけ）。
				// 古い世代の失敗は**いま表示中のフォームに影響させない**（これが
				// 無いと、開き直した直後のフォームが前回の失敗に巻き込まれる）。
				if (generation !== expressionFunctionsGeneration) return;
				// `expressionFunctionsRequested` は true のまま残す - **同じ表示の
				// まま即再要求しない**ため。式欄がいったん消えたときに上の分岐が戻す。
			});
	});

	/** 段階A の IME 状態のミラー（補完も変換中は開かない）。 */
	let exprCompletionComposing = false;
	/** ポップアップが開いているか。 */
	let completionOpen = $state(false);
	/** いま補完しているセグメントの情報（`completionContextAt` の結果）。 */
	let completionContext: CompletionContext | null = $state(null);
	/** 選択中の候補（`visibleCompletionCandidates` に対する添字）。 */
	let completionActiveIndex = $state(0);
	/** ポップアップの位置（キャレット行の左上とその行の高さ、クライアント座標）。 */
	let completionAnchor = $state({ x: 0, y: 0, lineHeight: 16 });
	/**
	 * 候補を確定したときの `input` 再送で {@link refreshCompletion} が走って
	 * しまうのを止める門（確定直後に開き直すかは `completionInsertion` の
	 * `reopen` が決めるので、再入で勝手に開かせない）。
	 */
	let suppressCompletionRefresh = false;
	/**
	 * #380 レビュー対応A: **補完を「閉じたままにしておく」門**。立っている間は
	 * 自動トリガー（`force` でない `refreshCompletion`）での再オープンを抑止する。
	 *
	 * これが無いと、関数表のフェッチが Escape の後に解決したときに
	 * `refreshCompletion()` が「フォーカスがあって2文字以上」を見て**新規
	 * トリガーとして開き直す**（通常のネットワーク遅延で Escape の約束が破れる）。
	 *
	 * **立てる場所（すべて {@link dismissCompletion} 経由。ここ以外で立てない）**:
	 *
	 * - `Escape`（{@link handleExpressionKeydown}）
	 * - **カーソル移動で閉じたとき**（`ArrowLeft`/`ArrowRight`/`Home`/`End`/
	 *   `PageUp`/`PageDown`。#380 レビュー対応1 - ここが `closeCompletion` の
	 *   ままだと「打ち直せば開く」と言いながらフェッチ解決で勝手に開いた）
	 * - ポップアップの `onClose`（外側クリック / スクロール / リサイズ）
	 * - 式欄のクリック・フォーカス喪失（{@link handleExpressionCaretLost}）
	 * - 候補の確定後（{@link acceptCompletion}。次の階層は `force` で開く）
	 * - モード遷移（`drawerMode`/`selected?.id` の変化）と式欄の消滅
	 * - **段階C の「一覧から挿入」の挿入**（{@link insertTagRefIntoExpression}。
	 *   合成 `input` を投げる**前**に立てる）
	 *
	 * **関数表フェッチとの関係**: この門とは別に、関数表の要求は**世代**
	 * （{@link expressionFunctionsGeneration}）で管理していて、式欄が消えている
	 * 間に解決した応答は成功も失敗も捨てる。門は「開かない」ためのもの、世代は
	 * 「古い応答を反映しない」ためのもので、役割が違う。
	 *
	 * **降ろす場所（1箇所だけ）**: {@link handleExpressionInput} と
	 * {@link handleExpressionCompositionEnd} の、**式欄にフォーカスがある
	 * ＝実際のユーザー打鍵**のときだけ（#380 レビュー対応2）。段階C の
	 * 「一覧から挿入」は**未フォーカスのまま合成 `input` を dispatch する**ので、
	 * ここを無条件に降ろすと「挿入直後は `activeElement` ガードで閉じられるのに、
	 * 関数表の遅延取得が解決した時点ではもうフォーカスがあるので開いてしまう」
	 * という抜け道になる。
	 *
	 * **`Ctrl+Space` / `Ctrl+.`（`force`）はこの門を無視して開く** - ユーザーが
	 * 明示的に求めているため。リアクティブに読まないので `$state` 不要。
	 */
	let completionDismissed = false;

	/** ポップアップに一度に出す最大件数（超過分は「他 N 件」と表示する）。 */
	const COMPLETION_LIMIT = 20;

	/**
	 * 第1・第2セグメントの補完で `completionCandidates` に渡す空の除外マップ。
	 * 使い回しの定数にしてあるのは、ここで `new Map()` を作ると
	 * `allCompletionCandidates` の戻り値が毎回新しい参照になるため（#380
	 * レビュー対応3 - 除外マップを読むのは第3セグメントのときだけにする）。
	 */
	const NO_BLOCKED_COMPLETION_TAGS: ReadonlyMap<number, string> = new Map();

	/**
	 * 接続名 → グループ名 → タグ の索引。**一覧が変わったときだけ**組み直す
	 * （毎キーストロークでは組み直さない - `expressionCompletion.ts` の
	 * `buildCompletionIndex` doc comment 参照）。
	 *
	 * **`visibleTags` から組む**（#380 レビュー対応10）。ここと
	 * `insertBlockedReasons` で参照するタグ配列が違うのは意図的で、見ている
	 * ものが違うため:
	 *
	 * - **候補に出すもの = 画面に見えているもの = `visibleTags`**。削除猶予中
	 *   （`deferredDelete.pendingIds`、取り消し待ち）のタグは一覧から消えている
	 *   のに補完には出る、という食い違いを避ける。挿入できてしまうと、猶予が
	 *   明けた時点で参照切れになり保存もチェックも落ちる。
	 * - **循環の判定（`insertBlockedReasons`）= サーバー上に存在するもの = 生の
	 *   `tags`**。猶予中のタグもサーバー上にはまだあるので、それを中継する循環を
	 *   見落とすと「挿入できたのにサーバーが `cycle` で拒否する」ことになる
	 *   （#379 レビューで逆向きの指摘を受けて直した箇所 - 戻さないこと）。
	 */
	const completionIndex = $derived(buildCompletionIndex(connections, groups, visibleTags));

	/**
	 * 現在の文脈に対する候補全件（上限で切る前）。
	 *
	 * 除外マップ（`insertBlockedReasons`、段階C と共有）は**第3セグメント
	 * （タグ候補）のときだけ読む** - `$derived` は読まれたときだけ計算される
	 * ので、接続・グループの補完では全カタログ規模の依存グラフ構築が走らない
	 * （#380 レビュー対応3。`insertBlockedReasons` の doc comment 参照）。
	 */
	const allCompletionCandidates = $derived.by((): CompletionCandidate[] => {
		if (!completionOpen || completionContext === null) return [];
		const blocked =
			completionContext.kind === 'segment3' ? insertBlockedReasons : NO_BLOCKED_COMPLETION_TAGS;
		return completionCandidates(completionContext, completionIndex, expressionFunctions, blocked);
	});

	/** 実際にポップアップへ出す候補（先頭 {@link COMPLETION_LIMIT} 件）。 */
	const visibleCompletionCandidates = $derived(allCompletionCandidates.slice(0, COMPLETION_LIMIT));

	/** ポップアップを描くか（候補0件では出さない）。 */
	const completionVisible = $derived(completionOpen && visibleCompletionCandidates.length > 0);

	/**
	 * 開いている間に候補が変わったときの後始末（#380 レビュー対応4・B）。
	 * `refreshCompletion` は自分が計算した直後しか見ないので、その後に一覧が
	 * 更新される（カタログの再取得・タグの削除・関数表の到着）と状態がずれる:
	 *
	 * - **0件になったら閉じる**。キー処理は `completionVisible` で守ってあるが、
	 *   状態として矛盾を残さない。
	 * - **1件以上に減ったら `completionActiveIndex` を末尾へクランプする**。
	 *   6件→2件で添字が5のまま残ると、`aria-activedescendant` が存在しない
	 *   option を指し、Enter/Tab が `acceptCompletion(5)` を呼んで無反応になる。
	 */
	$effect(() => {
		if (!completionOpen) return;
		const count = visibleCompletionCandidates.length;
		if (count === 0) {
			untrack(() => closeCompletion());
			return;
		}
		const clamped = clampCompletionIndex(completionActiveIndex, count);
		if (clamped !== completionActiveIndex) {
			untrack(() => {
				completionActiveIndex = clamped;
			});
		}
	});

	/**
	 * 式欄の `aria-activedescendant`。ポップアップはフォーカスを持たない
	 * （`CompletionPopup.svelte` の doc comment 参照）ので、選択中の候補は
	 * この属性で支援技術へ伝える。
	 */
	const completionActiveDescendantId = $derived(
		completionVisible ? completionOptionId(completionActiveIndex) : undefined
	);

	/** 状態を畳むだけ（自動トリガーの抑止はしない）。 */
	function closeCompletion(): void {
		completionOpen = false;
		completionContext = null;
		completionActiveIndex = 0;
	}

	/**
	 * **ユーザーの意思で閉じた**ときはこちらを使う（#380 レビュー対応A）:
	 * 次の `input` まで自動トリガーでの再オープンを抑止する
	 * （{@link completionDismissed} の doc comment 参照）。
	 */
	function dismissCompletion(): void {
		completionDismissed = true;
		closeCompletion();
	}

	/**
	 * キャレット位置のクライアント座標を**段階A の `.expr-mirror` から**得る。
	 *
	 * ミラーは textarea と box model（font/padding/border/折り返し）が完全に
	 * 一致するよう作ってあるので、同じクラスの要素を1つ複製して
	 * 「キャレットまでの文字列 + 0幅の目印」を入れれば、目印の矩形が
	 * そのままキャレットの矩形になる。**新しい座標計算は発明しない**
	 * （実装指示）。複製は測定のあと即座に取り除く。
	 *
	 * **`caret` に渡すのは現在のキャレット位置（`selectionStart`）**であって
	 * 補完対象の prefix の先頭ではない（#380 レビュー対応4）: ポップアップは
	 * `CompletionPopup.svelte` の契約どおり**キャレットに追従**する。
	 */
	function caretAnchor(el: HTMLTextAreaElement, caret: number): DOMRect | null {
		const wrap = el.parentElement;
		const mirror = wrap?.querySelector('.expr-mirror');
		if (!wrap || !mirror) return null;
		// 属性（= `class="expr-mirror"`）だけ写した空の複製。`.expr-field-wrap`
		// の子として挿すので CSS もそのまま効く。
		const probe = mirror.cloneNode(false) as HTMLElement;
		probe.style.visibility = 'hidden';
		probe.textContent = el.value.slice(0, caret);
		const marker = document.createElement('span');
		// 0幅スペース: 幅を持たずに行の高さだけを持つ目印。
		marker.textContent = '​';
		probe.appendChild(marker);
		wrap.appendChild(probe);
		const rect = marker.getBoundingClientRect();
		probe.remove();
		// #380 レビュー対応1: 式欄は `rows="2"` なので長い式ではスクロールするが、
		// ミラー（`overflow: hidden`）はスクロールしない - 素の矩形は「スクロール
		// していないときのキャレット位置」になり、2行を超えた式ではポップアップが
		// 画面外へ出る。textarea のスクロール量を引いて可視位置へ戻す。
		return new DOMRect(rect.left - el.scrollLeft, rect.top - el.scrollTop, rect.width, rect.height);
	}

	/**
	 * 開いているポップアップの座標だけ取り直す（開閉も候補も変えない）。
	 *
	 * 式欄は `rows="2"` なので、長い式を打っていると**編集のたびに自動スクロール
	 * する**。そのスクロールで閉じてしまうとポップアップが一番役に立つ場面で
	 * 使えないので、`CompletionPopup` 側は式欄由来のスクロールをこれに振り分ける
	 * （ページ・ペインのスクロールは従来どおり閉じる）。基準はポップアップを
	 * 開いたときのキャレット（`context.replaceTo`）。
	 */
	function reanchorCompletion(): void {
		const el = exprTextareaEl;
		const context = completionContext;
		if (!el || !context) return;
		const anchor = caretAnchor(el, context.replaceTo);
		if (anchor) {
			completionAnchor = { x: anchor.left, y: anchor.top, lineHeight: anchor.height || 16 };
		}
	}

	/**
	 * 式欄の現在の状態から補完を開き直す（あるいは閉じる）。
	 *
	 * 開く条件（実装指示「トリガー」）は
	 * - `force`（Ctrl+Space / Ctrl+. / 上位セグメント確定直後の開き直し）
	 * - 既に開いている（打鍵に追従して絞り込む）
	 * - ドットを打った直後（第2・第3セグメントの前方一致が空）
	 * - 2文字以上の前方一致
	 *
	 * **IME 変換中は開かない**（段階A の `isComposing` をそのまま見る）。
	 * 候補が0件なら開かない（空のポップアップを出さない）。
	 */
	/**
	 * 式欄に実フォーカスがあるか。「自動トリガーを走らせてよいか」と
	 * 「{@link completionDismissed} を降ろしてよいか」の**両方**がこれで決まる
	 * （段階C の合成 `input` を打鍵と区別する唯一の手掛かり）。
	 */
	function isExpressionFieldFocused(): boolean {
		return exprTextareaEl !== null && document.activeElement === exprTextareaEl;
	}

	function refreshCompletion(options: { force?: boolean } = {}): void {
		if (suppressCompletionRefresh) return;
		// #380 レビュー対応A: 明示的に閉じた後は、次の打鍵まで自動では開かない
		// （`force` = Ctrl+Space / Ctrl+. / 上位セグメント確定直後の開き直しは通す）。
		if (options.force !== true && completionDismissed) return;
		const el = exprTextareaEl;
		if (!el || exprCompletionComposing) {
			closeCompletion();
			return;
		}
		// #380 レビュー対応1: **自動トリガーは式欄にフォーカスがあるときだけ**。
		// 段階C の「一覧から挿入」（`insertTagRefIntoExpression`）は、グリッドの行を
		// クリックした直後＝**式欄が未フォーカスのまま**合成 `input` を dispatch して
		// から `focus()` する。ここでフォーカスを問わないと、その合成 `input` を
		// 打鍵と同じに扱って「もう完成している参照」に対して補完を開いてしまい、
		// 続くキー操作もポップアップに奪われる（段階B が段階C を壊す形）。
		// **合成 `input` による段階A のライブチェックはこの判定の外**なので従来どおり
		// 走る。通常のタイピングと IME 確定は必ずフォーカスがあるので影響しない。
		// `force`（Ctrl+Space / Ctrl+. / 上位セグメント確定直後の開き直し）は
		// ユーザーの明示操作なので通す（いずれも直前に式欄へフォーカスがある）。
		if (options.force !== true && !isExpressionFieldFocused()) {
			closeCompletion();
			return;
		}
		const caret = el.selectionStart ?? el.value.length;
		const context = completionContextAt(el.value, caret);
		if (context === null) {
			closeCompletion();
			return;
		}
		// 開閉の判断は純関数（`shouldOpenCompletion`）。**開いている間の短絡は
		// 「いまのトークンがまだ続いている」ときだけ**で、区切り文字（空白・
		// 先頭ハイフン等）を打つと素直に閉じる（#380 レビュー対応1）。
		if (!shouldOpenCompletion(context, { force: options.force, alreadyOpen: completionOpen })) {
			closeCompletion();
			return;
		}

		// #380 レビュー対応4: 基準は**キャレット（`selectionStart`）**であって
		// prefix の先頭ではない（`line1` と打ち進めるとポップアップも右へ動く）。
		const anchor = caretAnchor(el, caret);
		completionContext = context;
		completionOpen = true;
		completionActiveIndex = 0;
		if (anchor) {
			completionAnchor = { x: anchor.left, y: anchor.top, lineHeight: anchor.height || 16 };
		}
		// 候補が0件なら開いたままにしない（`allCompletionCandidates` は
		// `completionContext`/`completionOpen` から導出されるので、ここで
		// 読めば今の文脈の件数になる）。
		if (allCompletionCandidates.length === 0) closeCompletion();
	}

	/**
	 * 候補を確定する。挿入は**段階C と同じ作法**（`setRangeText` + `input`
	 * イベント再送 + フォーカスを式欄へ戻す）で、段階A のチェックがそのまま走る。
	 * 接続・グループを確定したときは名前 + `.` を入れて**次の階層を開き直す**。
	 */
	function acceptCompletion(index: number): void {
		const candidate = visibleCompletionCandidates[index];
		const context = completionContext;
		const el = exprTextareaEl;
		if (!candidate || !context || !el) return;
		// #380 レビュー対応5: **確定の直前にキャレットを検証する**。ポップアップが
		// 開いている間に `input` を伴わずキャレット・選択範囲だけが動く経路
		// （`PageUp`/`PageDown`・`Ctrl+A`・マウスのクリックやドラッグ・外部からの
		// `setSelectionRange`）はいくらでもあり、閉じるキーの列挙では漏れる。
		// ずれていたら**挿入せずに閉じる**（古い `replaceFrom`/`replaceTo` の位置へ
		// 書き込んで式を壊さない）。
		if (!completionContextMatchesCaret(context, el.selectionStart ?? -1, el.selectionEnd ?? -1)) {
			closeCompletion();
			return;
		}
		const { text, reopen } = completionInsertion(candidate);
		// #380 レビュー対応1: 先行セグメントの綴りが登録と違う（`LINE1.` と打った）
		// ときは、**参照トークンの先頭から**置き換えてそこも正式名へ直す - 式言語の
		// タグ参照は大文字小文字を区別するので、直さないと保存前チェックが必ず
		// `unknown_tag` で弾く。`replaceTo` は変えないので、上のキャレット検証とは
		// 干渉しない。
		const replaceFrom =
			candidate.canonicalPrefix === null ? context.replaceFrom : context.tokenStart;
		const insertText =
			candidate.canonicalPrefix === null ? text : `${candidate.canonicalPrefix}${text}`;

		suppressCompletionRefresh = true;
		el.setRangeText(insertText, replaceFrom, context.replaceTo, 'end');
		el.dispatchEvent(new Event('input', { bubbles: true }));
		suppressCompletionRefresh = false;

		el.focus();
		// 確定も「ユーザーの意思で閉じた」扱い - 続けて次の階層を開くのは
		// `reopen` の `force` 経由だけにする（フェッチ解決などで勝手に開かない）。
		dismissCompletion();
		if (reopen) refreshCompletion({ force: true });
	}

	function moveCompletionActive(delta: number): void {
		const count = visibleCompletionCandidates.length;
		if (count === 0) return;
		completionActiveIndex = (((completionActiveIndex + delta) % count) + count) % count;
	}

	/**
	 * 式欄の `keydown`。**Esc の優先順位**（実装指示）: ポップアップが開いて
	 * いる間の Esc は**ポップアップだけ**を閉じ、段階C の「一覧から挿入」
	 * トグルは OFF にしない。トグル側の Esc は `window` の keydown リスナーな
	 * ので、ここで `stopPropagation` すれば届かない。
	 *
	 * 開く操作は **Ctrl+Space と Ctrl+.** の併用: Ctrl+Space は Linux の ibus
	 * と Windows の IME が入力ソース切り替えに取ることがあり、アプリまで
	 * 届かない環境がある。どちらか一方だけだと「補完が開かない環境」が
	 * 生まれるため両方に割り当てる。
	 */
	function handleExpressionKeydown(event: KeyboardEvent): void {
		// #380 レビュー対応15: **IME 変換中は明示トリガーの分岐に入らない**
		// （`preventDefault` もしない）。`refreshCompletion` 側で表示は抑止して
		// いたが、キー自体をここで消費してしまうと、`Ctrl+Space` を入力ソース
		// 切り替えに使っている IME の操作をアプリが握りつぶす。変換中に補完を
		// 開く意味は無いので `Ctrl+.` も同じ扱いにして、そのまま IME へ渡す。
		// 変換が終われば従来どおり両方で開ける。
		const composing = exprCompletionComposing || event.isComposing;
		if (
			!composing &&
			(event.ctrlKey || event.metaKey) &&
			(event.code === 'Space' || event.key === '.')
		) {
			event.preventDefault();
			refreshCompletion({ force: true });
			return;
		}
		// #380 レビュー対応4: ガードは `completionOpen` ではなく
		// **`completionVisible`**（開いている かつ 候補が1件以上）。候補が空の
		// まま開きっぱなしになると、ポップアップは描画されていないのに
		// Enter/Tab/矢印キーだけ奪われる。
		if (!completionVisible) return;
		switch (event.key) {
			case 'Escape':
				event.preventDefault();
				// 「一覧から挿入」トグルの Esc（window リスナー）へ渡さない。
				event.stopPropagation();
				// 明示的に閉じたので、次の打鍵まで自動では開き直さない。
				dismissCompletion();
				break;
			case 'ArrowDown':
				event.preventDefault();
				moveCompletionActive(1);
				break;
			case 'ArrowUp':
				event.preventDefault();
				moveCompletionActive(-1);
				break;
			case 'Enter':
			case 'Tab':
				event.preventDefault();
				acceptCompletion(completionActiveIndex);
				break;
			case 'ArrowLeft':
			case 'ArrowRight':
			case 'Home':
			case 'End':
			case 'PageUp':
			case 'PageDown':
				// キャレットが動くと文脈が変わる - いったん閉じる（打ち直せば開く）。
				// **これは UX のための早期クローズにすぎない**（列挙から漏れた経路
				// ＝`Ctrl+A`・マウス操作などは `acceptCompletion` のキャレット検証が
				// 受け止める。#380 レビュー対応5）。
				// #380 レビュー対応1: `closeCompletion` ではなく `dismissCompletion`。
				// ここで門を立てないと、直後に関数表のフェッチが解決したときに同じ
				// 文脈を再評価して開き直してしまい、「打ち直せば開く」と食い違う。
				dismissCompletion();
				break;
		}
	}

	/**
	 * 式欄の `input`（段階A のチェックのあとに呼ぶ）。
	 *
	 * #380 レビュー対応2: 抑止を解くのは**式欄にフォーカスがある実打鍵**のときだけ。
	 * 段階C の「一覧から挿入」は未フォーカスのまま合成 `input` を dispatch する
	 * ので、無条件に解くと抑止が漏れる（{@link completionDismissed} の doc
	 * comment 参照）。
	 */
	function handleExpressionInput(): void {
		if (isExpressionFieldFocused()) completionDismissed = false;
		refreshCompletion();
	}

	function handleExpressionCompositionStart(): void {
		exprCompletionComposing = true;
		closeCompletion();
	}

	/**
	 * #380 レビュー対応1: **フラグを戻すだけでなく補完も更新する**。ブラウザに
	 * よっては確定文字列ぶんの `input` が composition 中に発火するため、
	 * `handleExpressionInput` が（`exprCompletionComposing` の抑止で）ポップ
	 * アップを閉じたまま二度と開かない、という状態になりうる。段階A の
	 * `ExpressionCheckController.onCompositionEnd` が確定直後の内容で
	 * チェックを再スケジュールしているのと同じ扱いにする。
	 */
	function handleExpressionCompositionEnd(): void {
		exprCompletionComposing = false;
		// IME の確定も「打鍵」なので、抑止を解いてから評価する（合成 `input` と
		// 同じ理由でフォーカスを条件にする - {@link handleExpressionInput} 参照）。
		if (isExpressionFieldFocused()) completionDismissed = false;
		refreshCompletion();
	}

	/** マウスでキャレットを動かした・式欄から離れた（候補クリックは除く）。 */
	function handleExpressionCaretLost(): void {
		dismissCompletion();
	}

	/**
	 * #375: 編集ペインのヘッダー「閉じる」ボタン。現行 Drawer の `×` と同じ
	 * 役割・同じ経路（`onRequestClose` → 許可されたら `onclose`）を、ペイン側でも
	 * そのまま踏襲する - 未保存確認は従来どおり `confirmDiscardIfNeeded`。
	 */
	function requestCloseEditPane(): void {
		if (!confirmDiscardIfNeeded()) return;
		closeDrawer();
	}

	/**
	 * T18-1（TAG-UX-C 一部、docs/hub/banto-hub-desktop-plan.md §9.4）: 現在開いて
	 * いる Drawer が busy（作成/保存/検証/登録のいずれかを実行中）かどうか。
	 * `drawerMode` は常に高々1つしか開いていないため、これらのフラグの
	 * どれか1つでも立っていれば「今開いている Drawer」の処理中とみなせる。
	 *
	 * T19 S2-c2（UX-40）: 削除は `deleting` フラグでの busy 化をやめた -
	 * `handleDelete` は confirm 通過後すぐドロワーを閉じる（実削除は
	 * `deferredDelete` が数秒後に行う）ため、削除中というドロワー開放中の
	 * 状態そのものが無くなった。
	 */
	function isDrawerBusy(): boolean {
		return (
			creating ||
			saving ||
			validating ||
			applyingContinuous ||
			structValidating ||
			applyingStruct ||
			csvValidating ||
			csvApplying ||
			csvUpdateValidating ||
			csvUpdateApplying
		);
	}

	/**
	 * T18-1（TAG-UX-C 一部）: 現在開いている Drawer のフォームが、開いた
	 * 時点のスナップショット（`*Baseline`）から変更されているか。
	 * CSV インポートはテキスト入力のフォームを持たないため、
	 * 「ファイルを解析済みか（`csvParseResult !== null`）」を dirty 相当
	 * として扱う（同じ `isFormDirty` ヘルパーで一貫させる - baseline 側は
	 * 常に未解析状態の `null`）。
	 */
	function isDrawerDirty(): boolean {
		switch (drawerMode) {
			case 'create':
				return isFormDirty(createBaseline, createForm);
			case 'edit':
				return isFormDirty(editBaseline, editForm);
			case 'continuous':
				return isFormDirty(continuousBaseline, continuousForm);
			case 'struct':
				return isFormDirty(structBaseline, structForm);
			case 'csv':
				return isFormDirty(null, csvParseResult);
			default:
				return false;
		}
	}

	/**
	 * T18-1（TAG-UX-C 一部）: Drawer を閉じる・別のタグ行を選ぶ・画面遷移
	 * する、のいずれの経路でも同じ確認を行う共通ヘルパー。
	 * - busy 中は何もできない（`false` を返し、呼び出し元の操作を止める）。
	 * - dirty なら `window.confirm` で確認し、キャンセルされたら `false`。
	 * - busy でも dirty でもなければ `true`（即座に進めてよい）。
	 */
	function confirmDiscardIfNeeded(): boolean {
		if (isDrawerBusy()) return false;
		if (drawerMode !== null && isDrawerDirty() && !window.confirm('変更を破棄しますか？')) {
			return false;
		}
		return true;
	}

	/**
	 * 2026-09-15 追補（誤爆防止、TAG-UX-C 追補）: `Drawer`/`Modal` の
	 * `onBlockedClose` - 未保存のまま Esc かオーバーレイクリックで閉じようと
	 * して弾かれたときの案内。`×` を押せば従来どおり `confirmDiscardIfNeeded`
	 * の確認が出て閉じられることを一言添える。
	 */
	function notifyBlockedClose(): void {
		toastStore.push('info', '未保存の変更があります。閉じるには × を押してください。');
	}

	/**
	 * T19 S1-c（UX-33、旧 T18-2d「ツリーで選択中の接続／グループを単票・
	 * 連続登録へプリセットする」を置き換え）: ツールバーの「新規登録」は
	 * `registrationTarget`（ツリー選択から決まる、依存ゼロの純関数
	 * `resolveRegistrationTarget` 参照）が非 `null` のときしか表示されない
	 * ため、開いた時点で必ず対象グループが1つに決まっている。旧実装は
	 * 「プリセットするだけ（変更可能）」だったが、UX-33「選択されたグループ
	 * に対して登録する」に合わせ、`tagKind`・`collectionGroupId` の両方を
	 * その場で確定し（`createGroupLocked = true`）、`tagFields` snippet 側で
	 * 該当 `<select>` を `disabled` にする（下の呼び出し箇所参照）。
	 * プリセットした値は `createBaseline` にも入れるので dirty 扱いには
	 * ならない（まだ何も入力していない状態を dirty と誤認しない - 旧実装と
	 * 同じ配慮）。
	 *
	 * `registrationTarget` が `null`（呼び出し元の異常系 - 通常はボタン自体が
	 * 出ないため到達しない）の場合は、フォールバックとして旧来どおり空の
	 * `tagKind: 'plc'` から始める未確定フォームを開く。
	 */
	function openCreateDrawer(): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		const target = registrationTarget;
		const next = blankForm();
		if (target !== null) {
			next.collectionGroupId = String(target.groupId);
			next.tagKind = target.tagKind;
		}
		createForm = next;
		createBaseline = { ...next };
		createErrors = {};
		resetCreateExprCheck();
		createAddressPreflight = blankAddressPreflight();
		// S3: 前回開いたときの「列を取得」結果を引き継がない - 対象グループが
		// 変わりうるため。
		createDescribeState = blankDescribeState();
		editConflict = null;
		duplicateSource = null; // T18-3a: 通常の新規作成では複製元差分パネルを出さない
		createGroupLocked = target !== null;
		// 2026-09-01: 空フォームなので「名前が空」から始まる - プリフィル対象。
		createNameTouched = false;
		lastTreeMenuNodeEl = null;
		drawerMode = 'create';
		return true;
	}

	/**
	 * T18-3a（docs/hub/banto-hub-t18-design.md「T18-3a タグ複製」、TAG-UX-D
	 * 前半「『このタグを複製』、型/単位/スケーリング/しきい値を引継ぎ名前と
	 * アドレスのみ変更する」）: `t` を複製元に create Drawer を開く。
	 * `openCreateDrawer` を土台にし、`blankForm()` の代わりに「複製元タグ→
	 * フォーム変換」（edit フローが使っている `formFromTag`、同じ変換を
	 * ここでも再利用する）→ `buildDuplicateFormValues`（`tagDuplicate.ts`）
	 * で名前・アドレスだけ調整した値を `createForm`/`createBaseline` の
	 * 初期値にする。`createBaseline` にも同じ値を入れるのは
	 * `openCreateDrawer` の既存 preset と同じ理由 - まだ何も入力していない
	 * 状態（複製名・空アドレスが入っただけ）を dirty と誤認しないため。
	 *
	 * `drawerMode` は `'create'` のまま（複製も「新規作成」であり、保存は
	 * 既存 `handleCreate`/`createTag` をそのまま使う - 既存タグを上書き
	 * しない受け入れ条件は、この経路が常に POST 新規作成であることで自然に
	 * 満たされる）。`duplicateSource` に複製元タグを保持し、`duplicateDiff`
	 * （上で宣言済みの `$derived`）が保存前の差分パネルに使う。
	 */
	function openDuplicateDrawer(t: Tag): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		// 2026-08-31 オーナー決定: タグ名の一意性は全体一意→収集グループ内一意へ
		// 緩和された（サーバー側 `crates/banto-tags` migration 0011）。複製名が
		// 避けるべき既存名も複製元と同じ収集グループ内のものだけでよい -
		// 他グループの同名タグは合法な同名で、それを理由に `_copy2` へ
		// 繰り上げるのは不要な事故防止（最終的な一意性検証は既存どおり
		// サーバー側 `createTag` が正 - `tagDuplicate.ts` の doc comment参照）。
		const existingNames = visibleTags
			.filter((tag) => tag.collectionGroupId === t.collectionGroupId)
			.map((tag) => tag.name);
		const next = buildDuplicateFormValues(formFromTag(t), existingNames);
		createForm = next;
		createBaseline = { ...next };
		createErrors = {};
		resetCreateExprCheck();
		createAddressPreflight = blankAddressPreflight();
		// S3: 複製元と同じ収集グループを引き継ぐが、db タグの複製は無い
		// （db タグに「このタグを複製」導線が無い前提 - #264と同じ「無い
		// はずの経路でも壊れないよう安全側にリセットする」判断）ため、念の
		// ため空へ戻す。
		createDescribeState = blankDescribeState();
		editConflict = null;
		duplicateSource = t;
		// 2026-09-01: 複製名（`{元名}_copy` 等）は既に意味のある値が入って
		// いるため、プリフィル対象外として開始する（上の `createNameTouched`
		// 宣言のコメント参照 - アドレスを後から入力しても複製名を上書きしない）。
		createNameTouched = true;
		// T19 S1-c（UX-33）: 複製は複製元のグループを引き継ぐだけで、現在の
		// ツリー選択には従わない（従来どおり任意のグループへ変更できる）ため
		// `false`（`createGroupLocked` 宣言のコメント参照）。
		createGroupLocked = false;
		lastTreeMenuNodeEl = null;
		drawerMode = 'create';
		return true;
	}

	/**
	 * T19 S1-c（UX-33）: ツールバーの「連続登録」ボタンは、グループ未選択
	 * では表示されず、選択中でも `registrationTarget.supportsContinuous`
	 * が `false` のときは **表示されるが `disabled`** になる（virtual＝
	 * calc/mem 配下のグループ。連続登録は PLC アドレスの算術前提の機能で
	 * `tagKind` は常に `'plc'` のため。`resolveRegistrationTarget` の
	 * doc comment 参照）。押せる状態で到達した時点で対象グループは確定
	 * している。`continuousForm.collectionGroupId` を
	 * その対象で毎回上書きする - 前回開いたときに別グループを選んでいた
	 * 形跡が残っていても、常に「今ツリーで選択しているグループへ」を優先
	 * する。`continuousForm` 自体はリセットしない既存の挙動
	 * （`continuousNamePatternTouched` 宣言のコメント参照）は変えていない -
	 * 上書きするのは対象グループの1フィールドのみ。
	 */
	function openContinuousDrawer(): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		continuousBaseline = blankContinuousForm();
		editConflict = null;
		if (registrationTarget !== null && registrationTarget.supportsContinuous) {
			continuousForm.collectionGroupId = String(registrationTarget.groupId);
		}
		lastTreeMenuNodeEl = null;
		drawerMode = 'continuous';
		return true;
	}

	function openCsvDrawer(): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		editConflict = null;
		lastTreeMenuNodeEl = null;
		drawerMode = 'csv';
		return true;
	}

	function closeDrawer(): void {
		drawerMode = null;
		// #342 段階C: 「一覧から挿入」の解除はここでは行わない（#379 レビュー
		// 対応2 のモード遷移 `$effect` が `drawerMode` の変化で落とす）。
		// T18-1（TAG-UX-C 4点目、差分表示 UI）: Drawer を閉じたら競合パネルの
		// 状態も破棄する（`confirmDiscardIfNeeded` 経由の破棄確認は
		// `onRequestClose` が既に済ませている — ここは後始末のみ）。
		editConflict = null;
		// T18-3a: 複製元差分パネルの状態も、Drawer を閉じたらクリアする。
		duplicateSource = null;
		// T18-2b: 保留中のデバウンス preflight があれば止める - 閉じた後の
		// Drawer に対して古い結果が届いても表示先が無いので無害だが、
		// 不要な `/api/tags/batch` 呼び出し自体を止めておく。
		if (addressPreflightTimer !== undefined) clearTimeout(addressPreflightTimer);
	}

	// T18-1: 画面遷移（サイドバーの他画面リンク等）でも Esc/× と同じ破棄
	// 確認を行う。`confirmDiscardIfNeeded` が `false` を返した（busy 中、
	// または dirty で確認をキャンセルされた）場合は遷移そのものを止める。
	// T18-3e: 保留中のセル編集がある場合も同様に確認する（Drawer は開いて
	// いなくても、表編集の保留バッファは未保存の変更のため）。
	//
	// #1179 PR3a: このページの中の移動（URL のクエリだけが変わる - 戻る・進む・
	// 同じページへのリンク）は、ページを離れないので、対象・タブの切り替えと同じ
	// `confirmViewChange` で確かめる（表編集の保留はページに残るので確かめない）。
	// ページ内の操作の `goto`（`viewNavHrefs`）は `requestView` が確かめ済み。
	// ページを離れるときは、「設定」タブのフォームの未保存も確かめる。
	beforeNavigate((nav) => {
		if (nav.shallow) return;
		const to = nav.to?.url;
		if (to && viewNavHrefs.has(to.href)) return;
		if (to && !nav.willUnload && to.pathname === page.url.pathname) {
			const next = resolveTagsView(parseTagsView(to.searchParams), connections, groups, {
				loaded: registryLoaded
			}).view;
			if (!confirmViewChange(next)) nav.cancel();
			return;
		}
		if (!requestDiscardSettingsForm()) {
			nav.cancel();
			return;
		}
		if (drawerMode !== null && !confirmDiscardIfNeeded()) {
			nav.cancel();
			return;
		}
		if (pendingCellEdits.length > 0 && !confirmDiscardPendingCellEdits()) {
			nav.cancel();
		}
	});

	// --- T13-1: ツリーフィルタ + 検索 (docs/archive/ux-plan.md §4b) -----------------
	//
	// ツリー選択（接続 or グループ）と検索ボックス（名前・アドレスの部分
	// 一致、クライアントサイド）を両方満たす行だけを右ペインの BantoGrid
	// に渡す。サーバーへの問い合わせは発生しない（`tags` は既に全件
	// ロード済み）。

	type TreeFilter =
		{ type: 'all' } | { type: 'connection'; id: number } | { type: 'group'; id: number };
	let treeFilter: TreeFilter = $state({ type: 'all' });
	let searchQuery = $state('');

	/**
	 * #1255 段階 ②: 表の「現在値」「品質」「時刻」の列の値（WS 購読。タグモニタと同じ仕組み、
	 * `#lib/banto/tagValueStream.svelte.ts`）。購読の範囲はツリーで選んだ範囲（見えている行
	 * だけの購読ではない）。値は外部名をキーに別のマップで持ち、`tags`・行・選択・保留中の
	 * 編集は書き換えない。
	 */
	const valueStream = createTagValueStream({
		treeFilter: () => treeFilter,
		connections: () => connections,
		groups: () => groups,
		onConfigChanged: () => noteConfigChanged(),
		// #1199: つながるまでの間の知らせは届かないので、変わったものとして読み直す。
		onNoticeGap: () => noteConfigChanged()
	});

	// --- #1254: 値を見張る窓（追加パネル `watch`） ---------------------------------
	//
	// 見張っているタグの一覧（id の配列）は利用者ごとにサーバーへ保存する（`watchListStore.ts`）。
	// 一覧の変更はすべて操作（`WatchOp`）として保存の口に渡し、表示は口の `list` を写す。
	// 口は「サーバーの値 + まだ確かめられていない操作」を正とし、PUT が成功するまで操作を
	// 捨てず、周回のたびにサーバーの最新の値へ当て直す（PR #1282 のレビュー、2026-11-22 の
	// 作り直し）。保存の状態（`status`）は窓に出す（保存中・保存できていません・保存できません）。
	// 値は、ツリーの購読（上の `valueStream`）とは別の 2 本目のストリームで、見張っている
	// タグを**タグ ID で**購読し、値も ID で持つ（2026-11-22 オーナー決定、PR #1282 の再レビュー。
	// 外部名の形（ドット入りの接続名・グループ名）や、外部名の別のタグへの使い回しに左右され
	// ない。`tagValueStream.svelte.ts` 冒頭）。窓が画面に出ている間だけ、かつ一覧が空でない
	// ときだけ繋ぐ。
	// 消えたかは ID ごとの `GET /api/tags/{id}` の 404 で確かめる（ID は再利用されない。
	// PR #1282 の 4 回目のレビュー P2、`watchListStore.ts` 冒頭）。同時に 4 本まで。
	// 上限（100）の最終の判定は口の周回の中だけで、落ちた件数はここ（`onChange`）でだけ知らせる。
	const watchStore = createWatchListStore({
		checkTagIds: (ids, onResult) => checkIdsConcurrently(ids, getTagPresence, undefined, onResult),
		onChange: (change) => {
			syncWatchState();
			if (change.overLimit > 0) {
				toastStore.push(
					'error',
					`見張りは ${WATCH_LIMIT} タグまでです。${change.overLimit} 件は足していません。`
				);
			}
		}
	});
	onDestroy(() => watchStore.dispose());
	let watchIds = $state<number[]>(watchStore.list);
	let watchStatus = $state<WatchSaveStatus>(watchStore.status);
	function syncWatchState(): void {
		watchIds = watchStore.list;
		watchStatus = watchStore.status;
	}
	function applyWatchOp(op: WatchOp): ReturnType<typeof watchStore.apply> {
		const result = watchStore.apply(op);
		syncWatchState();
		return result;
	}
	void watchStore.load();
	// 消されたタグ（PR #1282 の再レビュー P2-2・4 回目のレビュー P2）: 保存の一覧から自動で
	// 消すための PUT はしない。ページの全件のタグ一覧の id は「生きている」の手がかりとして口に
	// 渡すだけ（`setKnownLiveIds`。一覧に無いことは「消えた」の根拠にしない）。口は一覧に無い id
	// だけを照会し、404 の id を表示から外す。照会の失敗・照会の前・読み直しの保留中で一覧に
	// まだ無い id は「確かめられないタグ」の行として出し、外せるようにする（`watchRows`）。
	$effect(() => {
		if (!registryLoaded) return;
		const tagIds = tags.map((t) => t.id);
		untrack(() => watchStore.setKnownLiveIds(tagIds));
	});

	const watchTagById = $derived(new Map(tags.map((t) => [t.id, t])));
	const watchedTags = $derived.by(() =>
		watchIds.flatMap((id) => {
			const tag = watchTagById.get(id);
			return tag === undefined ? [] : [tag];
		})
	);
	const watchPanelOnScreen = $derived(dock.isOnScreen('watch'));
	/** 購読するタグ ID（ページの一覧にあるものだけ。一覧に無い ID は行も出さない）。 */
	const watchSubscribeIds = $derived(watchedTags.map((t) => t.id));
	const watchStream = createTagValueStream({
		treeFilter: () => treeFilter,
		connections: () => connections,
		groups: () => groups,
		ids: () => watchSubscribeIds,
		enabled: () => watchPanelOnScreen && watchSubscribeIds.length > 0,
		// 別の所で消したタグの最後の値を「良好」のまま残さない: config_changed では、編集の
		// 保護（一覧の読み直しの保留）とは別に、見張りのストリームだけ購読し直す。スナップ
		// ショットは値のマップを置き換えるので、消えた ID の値は落ちて「値なし」になる（一覧の
		// 行は、保留が解けて一覧を読み直したときに落ちる）。同じ外部名で作り直された別 ID の
		// タグは ID が違うので、旧 ID の行に値は出ない。
		onConfigChanged: () => {
			watchStream.resubscribe();
			watchStore.retryNow();
			noteConfigChanged();
		},
		// ツリーの購読と同時に戻っても、読み直しは debounce で 1 回になる。
		onNoticeGap: () => noteConfigChanged()
	});
	// #1199: 無効・収集停止の判定（表・書き込み欄・見張りで共有）。状態はヘッダーの運転バーが
	// 周期で読んでいるものを使う。取得に失敗している間は使わない。
	const runStatus = $derived(runControl.statusFailed ? null : runControl.status);
	const collectionState = $derived(runStatus?.collection_state ?? null);
	// 文字列にして、状態の周回（3 秒）のたびに全行の判定を作り直さないようにする。
	// `null` は状態が不明で、空文字（読んでいる接続が無い）と区別する。
	const liveKey = $derived(
		runStatus === null ? null : liveConnectionIds(runStatus.connections).join(',')
	);
	const registryFresh = $derived(!configBehind && loadError === null);
	const stopReasonOf = $derived(
		createTagStopReasonResolver({
			connections,
			groups,
			collectionState,
			liveConnectionIds:
				liveKey === null ? null : liveKey === '' ? [] : liveKey.split(',').map(Number),
			registryFresh
		})
	);

	// 行の組み立て（一覧を読む前は出さない・一覧に無い id は「確かめられない」の行・値は ID で引く）は
	// `buildWatchRowViews`（別ウィンドウの `/panel/watch` と共有）。名前は一覧の名前（改名は読み直しで反映）。
	const watchRows = $derived.by((): WatchRowView[] =>
		buildWatchRowViews({
			ids: watchIds,
			loaded: registryLoaded,
			tagById: watchTagById,
			nameOf: externalNameForTag,
			values: watchStream.values,
			mode: watchStream.mode,
			isFlashing: (key) => watchStream.isFlashing(key),
			stopReasonOf
		})
	);

	/** 見張りに足す対象: 選択モードなら選んだ行、そうでなければ属性に出している行。 */
	const watchAddTargets = $derived.by((): number[] => {
		if (selectionMode) return [...selectedIds];
		return drawerMode === 'edit' && selected !== null ? [selected.id] : [];
	});

	function addWatchTags(ids: number[]): void {
		if (ids.length === 0) return;
		const result = applyWatchOp({ kind: 'add', ids });
		// 上限の判定はここでは仮（口の周回で確かめた後に `onChange` で知らせる）。
		// 別ウィンドウに出している間は dock には出さず（二重に出さない）、窓を前に出す。
		if (result.added > 0 || result.overLimit > 0) {
			if (watchPoppedOut) focusWatchWindow();
			else if (!dock.isVisible('watch')) dock.show('watch');
		}
		if (result.added === 0 && result.overLimit === 0) {
			toastStore.push('info', '選んだタグはすでに見張りにあります。');
		}
	}

	// 行の右クリックのメニュー。`BantoGrid` の `onRowContextMenu`（tyaro/banto#784）で受ける。
	// 行の右クリックのほか、ContextMenu キー・Shift+F10 でも呼ばれ、preventDefault はグリッドがする。
	interface WatchRowMenuState {
		x: number;
		y: number;
		ids: number[];
		triggerEl: HTMLElement | null;
	}
	let watchRowMenu: WatchRowMenuState | null = $state(null);

	function handleRowContextMenu(row: Tag, pos: { x: number; y: number }): void {
		const id = row.id;
		// 選択モードで選んだ行の上なら、選んだ行すべて。そうでなければ右クリックした行だけ。
		const ids = selectionMode && selectedIds.has(id) ? [...selectedIds] : [id];
		watchRowMenu = {
			x: pos.x,
			y: pos.y,
			ids,
			triggerEl: document.activeElement instanceof HTMLElement ? document.activeElement : null
		};
	}

	// OPC UA の NodeId のコピー（#1324 段 2）。Namespace URI は admin 限定の設定 API にあるので、
	// admin のセッションのときだけページを開いたときに 1 回読む。読めなければ項目を出さない（通知なし）。
	let opcUaNamespaceUri: string | null = $state(null);
	let opcUaNamespaceTried = false;
	$effect(() => {
		if (!isAdmin(sessionStore.role) || opcUaNamespaceTried) return;
		opcUaNamespaceTried = true;
		getOpcUaSettings().then(
			(s) => (opcUaNamespaceUri = s.namespaceUri),
			() => undefined
		);
	});

	function opcUaNodeIdsFor(ids: number[]): string[] {
		if (opcUaNamespaceUri === null) return [];
		const wanted = new Set(ids);
		const targets = tags
			.filter((t) => wanted.has(t.id))
			// グループが見つからない行は外部名が仮の表示なので写さない。
			.filter((t) => externalNamePrefixByGroupId.has(t.collectionGroupId))
			.map((t) => ({ dataType: t.dataType, externalName: externalNameForTag(t) }));
		return opcUaNodeIdLines(opcUaNamespaceUri, targets);
	}

	async function copyOpcUaNodeIds(ids: number[]): Promise<void> {
		const lines = opcUaNodeIdsFor(ids);
		if (lines.length === 0) return;
		try {
			await navigator.clipboard.writeText(lines.join('\n'));
			toastStore.push('success', `NodeId をコピーしました（${lines.length} 件）`);
		} catch {
			toastStore.push('error', 'コピーに失敗しました。');
		}
	}

	function closeWatchRowMenu(): void {
		if (!watchRowMenu) return;
		const trigger = watchRowMenu.triggerEl;
		watchRowMenu = null;
		restoreFocus(trigger, () => undefined);
	}

	// --- #1255: ほかの所での設定変更（WS の config_changed）の取り込み ------------
	//
	// 消したタグモニタは config_changed で一覧を読み直していた。吸収後も、別のブラウザや
	// API でタグ・接続が変わったら閲覧者の画面に出す。ただし登録の画面は編集の途中を
	// 持つので、読み直しで下書きの前提（`groups`・`connections`）を差し替えない:
	// - 続けて来た知らせ・このページの操作の直後の知らせは 500ms の debounce で 1 回にする。
	// - 知らせより後に始めた `reload()`（このページの操作の後の読み直しなど）が済んでいれば、
	//   何もしない。
	// - 編集の途中でなければ黙って `reload()`。途中なら読み直さず、ツールバーに
	//   「読み直す」を出す（知らせより後に始めた `reload()` が成功すれば消える）。
	// - `reload()` の最中に来た知らせは、debounce の間を置いて予約し直す（終わってから決める）。
	const CONFIG_CHANGED_DEBOUNCE_MS = 500;
	let configChangedTimer: ReturnType<typeof setTimeout> | null = null;
	let externalConfigChanged = $state(false);

	/** 読み直すと失われる・前提が変わる編集の途中か（`beforeNavigate` と同じ考え方。安全側）。 */
	function isEditingInProgress(): boolean {
		return (
			drawerMode !== null ||
			pendingCellEdits.length > 0 ||
			activeTab === 'settings' ||
			csvParseResult !== null ||
			csvRawTable !== null ||
			bulkAction !== null
		);
	}

	async function applyConfigChanged(): Promise<void> {
		configChangedTimer = null;
		if (loading) {
			// `reload()` の最中（このページの操作の後の読み直しなど、どこから呼ばれたものでも）。
			// 一覧が最新になるかは終わるまで分からないので、少し後にもう 1 回。
			scheduleConfigChangedReload();
			return;
		}
		if (!configBehind) return;
		if (isEditingInProgress()) {
			externalConfigChanged = true;
			return;
		}
		// 応答を待つ間に編集が始まったら、結果を当てずに「読み直す」の知らせへ戻す
		// （始める前だけでなく、当てる直前にも確かめる。2026-11-21 オーナーの再レビュー）。
		let skipped = false;
		const applied = await reload({
			skipApplyIf: () => (skipped = isEditingInProgress())
		});
		if (!applied && skipped) externalConfigChanged = true;
	}

	function noteConfigChanged(): void {
		configNoticeSeq += 1;
		configBehind = true;
		scheduleConfigChangedReload();
	}

	function scheduleConfigChangedReload(): void {
		if (configChangedTimer !== null) clearTimeout(configChangedTimer);
		configChangedTimer = setTimeout(() => void applyConfigChanged(), CONFIG_CHANGED_DEBOUNCE_MS);
	}

	async function reloadAfterExternalChange(): Promise<void> {
		// 「設定」タブの対象がほかの所で消されていると、読み直しの後の URL の正規化が
		// 「すべて」へ移してフォームを閉じる（未保存が黙って消える）。読み直す前に、
		// 対象・タブの切り替えと同じ未保存の確認を通す（取り消したら読み直さない）。
		if (!requestDiscardSettingsForm()) return;
		externalConfigChanged = false;
		await reload();
	}

	onDestroy(() => {
		if (configChangedTimer !== null) clearTimeout(configChangedTimer);
		configChangedTimer = null;
	});

	/**
	 * #1255 段階 ③: `?focus=` で渡された external_name の集合（保存後の「確認」リンク、
	 * T18-4c）。表の該当行を持続的に強調する（`tagRowClass`）。
	 */
	const focusSet = $derived(new Set(parseFocus(page.url.searchParams)));

	const treeSelectedId = $derived.by((): string => {
		if (treeFilter.type === 'all') return 'all';
		if (treeFilter.type === 'connection') return `conn:${treeFilter.id}`;
		return `group:${treeFilter.id}`;
	});

	// --- #1179 PR3a: 中央のタブと URL の状態 ---------------------------------
	//
	// docs/hub/banto-hub-ui-improvement-proposal.md §HUB への当てはめ（2026-11-17
	// オーナー決定）: 中央はタブで「タグ一覧」と「設定」を切り替える（「すべて」に
	// 「設定」は無い）。選択中の対象（`treeFilter`）とタブ（`activeTab`）は URL の
	// クエリに持ち（形は `#lib/banto/tagsView.ts`）、再読み込み・戻る・進むで同じ
	// 画面に戻る。
	//
	// - **画面の操作（ツリー・タブ）は状態を先に同期で変え、URL は後から追う**
	//   （`requestView`）。BantoTree は `selection` の制御で「呼び出しの直後の値」を
	//   正とし、違えば元の行へフォーカスごと戻す（banto の `BantoTree` の
	//   `selection` の doc）。URL の更新（`goto`）は非同期なので、URL から状態を
	//   決めると上下キーの移動のたびに元の行へ引き戻される。
	// - **URL から状態を決めるのは、戻る・進む・再読み込み・リンク**（下の
	//   `$effect`）。ページ内の `goto` が終わるまではその `$effect` を止める
	//   （`viewNavsInFlight`） - 途中の `reload()` で一覧が変わっても、古い URL で
	//   状態を巻き戻さない。取り消された・失敗した `goto` は、終わった時点の URL へ
	//   状態を戻す（同じ `$effect`）。
	// - **未保存の確認**は `confirmViewChange` の 1 か所（ページ内の操作は
	//   `requestView` から、戻る・進む・リンクは `beforeNavigate` から）。

	/** 中央のタブ（URL の `tab`）。「すべて」のときは常に `'list'`。 */
	let activeTab: TagsTab = $state('list');

	function currentView(): TagsView {
		return { target: treeFilter, tab: activeTab };
	}

	function applyView(view: TagsView): void {
		if (!sameTreeTarget(treeFilter, view.target)) treeFilter = view.target;
		if (activeTab !== view.tab) activeTab = view.tab;
	}

	/**
	 * 画面の状態を変えてよいか確かめる（キャンセルなら `false`）。確かめる前には
	 * 何も変えない（2 つ目の確認でキャンセルされても、1 つ目の破棄は起きない）。
	 *
	 * - 「設定」タブのフォーム: タブを離れる・対象が変わる（別の対象のフォームに
	 *   作り直す）ときに、部品の `requestDiscard`（Drawer の `×` と同じ判定・文言）。
	 * - 右の編集ペイン（#375）: 「設定」タブへ移るときは閉じる（オーナー決定）ので
	 *   `confirmDiscardIfNeeded`。**対象だけが変わるときは確かめず、ペインも閉じない**
	 *   （従来どおり）: ペインは非モーダルで、ツリーで対象を変えても入力は消えない
	 *   （提案書「未保存のまま別のタグやグループを選んだ場合は、入力を失わせない」）。
	 *   式の編集中にツリーで別のグループへ移り、一覧のタグを式へ挿入する流れ
	 *   （#342 段階C）もこれに頼っている。戻る・進むで対象だけが変わるときも同じ。
	 * - 表編集の保留（`pendingCellEdits`）はページの状態で、対象・タブを変えても
	 *   消えない（グリッドの絞り込みが変わるだけ）ので、ここでは確かめない。
	 */
	function confirmViewChange(next: TagsView): boolean {
		const current = currentView();
		const targetChanges = !sameTreeTarget(current.target, next.target);
		if (!targetChanges && current.tab === next.tab) return true;
		if (current.tab === 'settings' && !requestDiscardSettingsForm()) return false;
		const closePane = drawerMode !== null && next.tab === 'settings';
		if (closePane && !confirmDiscardIfNeeded()) return false;
		if (closePane) closeDrawer();
		return true;
	}

	/** ページ内の `goto`（`requestView`・URL の正規化）の行き先。`beforeNavigate` は確認を飛ばす。 */
	const viewNavHrefs = new Set<string>();
	/** 進行中のページ内の `goto` の数。0 になったら URL から状態を決め直す。 */
	let viewNavsInFlight = $state(0);
	/**
	 * いまの履歴の項目が、ツリーの上下キーなどの移動（BantoTree は選択が
	 * フォーカスに付いてくる）で積んだものか。続けてキーで動かす間は同じ項目を
	 * 置き換える（`replace`）。
	 *
	 * **履歴の積み方**: クリック・Enter・Space での対象の選択とタブの切り替えは
	 * 1 回ごとに積む（戻るで 1 つ前の対象・タブへ戻れる - ブラウザの戻ると同じ
	 * 「1 操作 = 1 歩」）。キーの移動は途中の行を全部積むと、戻るで 1 行ずつ
	 * 遡ることになり、目的の画面まで何度も押させるので、続いた移動は 1 項目に
	 * まとめる（移動を始める前の画面へは 1 回の戻るで戻る）。
	 */
	let viewEntryFromKeyNavigation = false;

	/**
	 * 画面の状態を `next` にする（ツリー・タブ・設定の中のグループのリンク）。
	 * 未保存の確認でキャンセルされたら `false` で、状態も URL も変えない。
	 */
	function requestView(next: TagsView, options: { keyNavigation?: boolean } = {}): boolean {
		if (sameTagsView(currentView(), next)) return true;
		if (!confirmViewChange(next)) return false;
		const keyNavigation = options.keyNavigation === true;
		const replace = keyNavigation && viewEntryFromKeyNavigation;
		viewEntryFromKeyNavigation = keyNavigation;
		applyView(next);
		void navigateToView(next, { replace });
		return true;
	}

	async function navigateToView(view: TagsView, options: { replace: boolean }): Promise<void> {
		const url = new URL(page.url.href);
		// 確認対象（`focus`）は対象・タブを替えても残す（`#lib/banto/tagsView.ts`）。
		url.search = tagsViewSearch(view, parseFocus(url.searchParams));
		// 先の `goto` がまだ終わっていない間は `page.url` が古いので、同じに見えても
		// 省かない（上下キーを続けて押し、元の行へ戻ったときに URL だけが先の行に残る）。
		if (url.href === page.url.href && viewNavsInFlight === 0) return;
		const href = url.href;
		viewNavHrefs.add(href);
		viewNavsInFlight += 1;
		try {
			// `reset: false`: フォーカスとスクロールを動かさない（同じページの中の切り替え）。
			await goto(url, { replace: options.replace, reset: false });
		} catch {
			// 失敗しても、下の `$effect` がその時点の URL へ状態を戻す。
		} finally {
			viewNavHrefs.delete(href);
			viewNavsInFlight -= 1;
		}
	}

	/**
	 * URL から画面の状態を決める（戻る・進む・再読み込み・リンク、とページ内の
	 * `goto` が取り消された場合）。一覧を読み終えたら、読めない値・一覧に無い id
	 * （存在しない、または削除された）は「すべて」へ倒し、URL も正規化した形
	 * （`tagsViewSearch`）へ置き換える（`replace` - 開けない画面を履歴に残さない）。
	 * **案内は URL から来た対象が見つからないときだけ**: 一度は一覧で見つかった
	 * 対象が消えた場合（選んでいた対象の削除、`lastFoundTarget`）は、削除の結果
	 * なので案内しない。読み込み前に URL から仮に当てた対象は「見つかった」に
	 * 数えない（再読み込みで存在しない id を開いたときも案内する）。
	 */
	let lastFoundTarget: TreeFilter = { type: 'all' };
	$effect(() => {
		const search = page.url.search;
		const loaded = registryLoaded;
		const currentConnections = connections;
		const currentGroups = groups;
		if (viewNavsInFlight > 0) return;
		const params = new URLSearchParams(search);
		const parsed = parseTagsView(params);
		const resolved = resolveTagsView(parsed, currentConnections, currentGroups, { loaded });
		untrack(() => {
			if (loaded && !resolved.missingTarget) lastFoundTarget = resolved.view.target;
			// 案内は、表示が変わるかとは別に判定する（すでに「すべて」を表示中に読めない・
			// 存在しない対象の URL で来ても出す）。URL はこのあと正規化されるので、出るのは 1 回。
			const wasFound = parsed.target !== null && sameTreeTarget(parsed.target, lastFoundTarget);
			if (loaded && resolved.missingTarget && !wasFound) {
				toastStore.push('info', MISSING_TREE_TARGET_MESSAGE);
			}
			if (!sameTagsView(currentView(), resolved.view)) applyView(resolved.view);
			if (loaded && search !== tagsViewSearch(resolved.view, parseFocus(params))) {
				void navigateToView(resolved.view, { replace: true });
			}
		});
	});

	afterNavigate((nav) => {
		// 戻る・進むで来た項目は、どの操作で積んだものか分からない。
		if (nav.type === 'popstate') viewEntryFromKeyNavigation = false;
	});

	// #1179 PR3b: 選んでいる対象をタグモニタと共有する（ナビのリンクが `?target=` に
	// 付ける、`#lib/treeSelection.svelte.ts`）。タブは共有しない。
	$effect(() => {
		sharedTreeTarget.set(treeFilter);
	});

	/** 中央のタブ。「すべて」には「設定」が無い（タブ列ごと出さない - `hideSingleTab`）。 */
	const viewTabs = $derived(
		treeFilter.type === 'all'
			? [{ id: 'list', label: 'タグ一覧' }]
			: [
					{ id: 'list', label: 'タグ一覧' },
					{ id: 'settings', label: '設定' }
				]
	);

	/**
	 * `Tabs` の `value` の関数バインディングの setter。タブを押すと呼ばれ、未保存の
	 * 確認でキャンセルされたら `activeTab` は変わらず、getter が元のタブを返す。
	 */
	function setActiveTabFromTabs(id: string | undefined): void {
		const tab: TagsTab = id === 'settings' ? 'settings' : 'list';
		requestView({ target: treeFilter, tab });
	}

	/** 「設定」タブに埋め込んだ接続先・収集グループのフォーム（`requestDiscard` を呼ぶため）。 */
	let connectionSettingsForm: ReturnType<typeof ConnectionDrawer> | undefined = $state();
	let groupSettingsForm: ReturnType<typeof CollectionGroupDrawer> | undefined = $state();

	const settingsConnection = $derived.by((): PlcConnection | null => {
		if (treeFilter.type !== 'connection') return null;
		const id = treeFilter.id;
		return connections.find((c) => c.id === id) ?? null;
	});
	const settingsGroup = $derived.by((): CollectionGroup | null => {
		if (treeFilter.type !== 'group') return null;
		const id = treeFilter.id;
		return groups.find((g) => g.id === id) ?? null;
	});
	/** DB Source（postgres）の接続のグループか（タグはいつも読み取り専用）。 */
	function isDbSourceGroup(group: CollectionGroup): boolean {
		const connection = connections.find((c) => c.id === group.plcConnectionId);
		return connection !== undefined && isDbSourceConnection(connection);
	}

	/** 接続先の「設定」に出す、配下の収集グループ。 */
	const settingsChildGroups = $derived.by((): CollectionGroup[] => {
		const connection = settingsConnection;
		return connection ? groups.filter((g) => g.plcConnectionId === connection.id) : [];
	});

	/** 「設定」タブのフォームを捨ててよいか（タブが「設定」でなければ確かめない）。 */
	function requestDiscardSettingsForm(): boolean {
		if (activeTab !== 'settings') return true;
		const form = treeFilter.type === 'connection' ? connectionSettingsForm : groupSettingsForm;
		return form ? form.requestDiscard() : true;
	}

	/** 「設定」タブに `kind`・`id` のフォームが出ているか。 */
	function isSettingsFormFor(kind: 'connection' | 'group', id: number): boolean {
		return activeTab === 'settings' && treeFilter.type === kind && treeFilter.id === id;
	}

	/**
	 * 「設定」タブに `kind`・`id` のフォームが出ていれば、ツリーの
	 * 右クリックの「再設定」「詳細を表示」は Drawer を重ねて開かず、そのフォームへ
	 * フォーカスを移す（同じ接続先・グループを 2 つのフォームで同時に編集させない -
	 * Drawer で保存すると、埋め込みのフォームは古い値のまま残る）。
	 */
	function focusSettingsFormFor(kind: 'connection' | 'group', id: number): boolean {
		if (!isSettingsFormFor(kind, id)) return false;
		const focusForm = () => {
			const host = document.querySelector<HTMLElement>('[data-testid="tag-settings-pane"]');
			const first = host ? focusablesIn(host)[0] : undefined;
			// 閲覧者の読み取り専用のフォームは入力が disabled で、保存・削除も無いので
			// `focusablesIn` が空になりうる。そのときはペイン自体（`tabindex="-1"`）へ。
			(first ?? host)?.focus();
		};
		if (treeDrawerOpen) {
			// 狭幅でツリーを帯から引き出している間は、引き出した pane が中央の上に
			// 重なっている。pane を戻し、(1) 部品が pane を隠す DOM 更新（中のフォーカスは
			// 帯のタブへ渡る）、(2) メニューを閉じた直後の `restoreFocus`（ツリーのノードへ
			// 戻そうとする）がすべて終わった**後**に移す。先に移すと後続の戻し処理に
			// 奪われる。2 回の `tick()` ＋ `requestAnimationFrame` で最後に走らせる。
			dock.closeFlyout();
			void tick()
				.then(() => tick())
				.then(() => requestAnimationFrame(focusForm));
			return true;
		}
		focusForm();
		return true;
	}

	/**
	 * 左ペインとそのトグルの名前（`ThreePaneDock` の `messages.threePaneLeft`）。
	 * #378（2026-09-16 オーナー決定）の狭幅のツリーの退避は、#1253 から部品の狭い表示
	 * （左端の帯）で、開いているかは `treeDrawerOpen`（`dock.flyoutPanel`）。
	 */
	const TREE_PANE_LABEL = '接続とグループ';
	/** 右ペイン（属性 = 編集のフォーム）の名前（`messages.threePaneRight`）。 */
	const ATTRIBUTE_PANE_LABEL = '属性';

	/**
	 * #381 レビュー対応5回目: ツリーを開き直せるトグル。コンテキストメニューを閉じた
	 * ときに戻り先（ツリーノード）が隠れていて戻せない場合のフォーカスの受け皿にする
	 * （`closeTreeContextMenu`）。#1253 から、狭い表示では左端の帯のタブ
	 * （部品の `data-dock-band-tab="left"`）、広い表示ではツールバーのトグル。
	 */
	function treeToggleElement(): HTMLElement | null {
		if (layoutNarrow) {
			return contentEl?.querySelector<HTMLElement>('[data-dock-band-tab="left"]') ?? null;
		}
		return treeToolbarToggleEl ?? null;
	}

	/*
	 * #381 レビュー対応3回目: **選択中の接続・収集グループが消えたら「すべて」へ
	 * 戻す**（削除された id で絞られたまま＝グリッドが常に空、を防ぐ）。#1179 PR3a
	 * から、判定は URL から画面を決める `$effect`（下の「URL と画面の状態」）の
	 * `resolveTagsView` が `pruneTreeFilter` を通して行う - 消えた対象は URL ごと
	 * 「すべて」へ置き換える。
	 */

	/**
	 * #381 レビュー対応8回目（層の約束・項目6、`@banto/ui` の `layering.ts`）: **下位の層を
	 * 開くなら上位の層を先に畳む。** サイドバー（z-index 710）はモーダルでは
	 * ないのでフォーカストラップで塞げず、開いたまま Tab でヘッダー経由この
	 * トグルへ到達できる。そのままツリー（枠の中のドロワー）を開くと重なりが逆順になり、
	 * Esc で下の層から閉じることになる。サイドバーは未保存状態を持たない常設
	 * ナビなので、閉じて安全（`Sidebar.svelte` のリンククリックでも閉じている）。
	 *
	 * #1179 PR2b: トグルは枠の帯にあり、押したことはページから拾えないので、
	 * **開いた遷移**で畳む（#1253 から、狭い表示でツリーが帯から引き出された =
	 * `treeDrawerOpen`）。依存はそれだけ（サイドバーの開閉では再実行しない - ツリーを
	 * 開いたあとでサイドバーを開くのは正しい重なりなので、そこで畳んではいけない）。
	 */
	$effect(() => {
		if (!treeDrawerOpen) return;
		untrack(() => {
			if (mobileNavStore.open) mobileNavStore.closeNav();
		});
	});

	/**
	 * #1253: 逆向き（ツリーを引き出したままサイドバーを開いた）も重ねない。部品の引き出した
	 * pane の Esc は `@banto/ui` の層（`data-esc-layer` のサイドバー）を見ないので、2 つが
	 * 重なると Esc が下のツリーから閉じてしまう（#381 の「手前から 1 層ずつ」に反する）。
	 * 押下・フォーカスの移動で開けば部品が先に pane を戻すが、それに頼らずサイドバーが
	 * 開いた遷移で戻す。依存はサイドバーの開閉だけ（上の `$effect` と打ち消し合わない）。
	 */
	$effect(() => {
		if (!mobileNavStore.open) return;
		untrack(() => {
			if (treeDrawerOpen) dock.closeFlyout();
		});
	});

	/**
	 * #378: ツリーを閉じていても「何で絞り込まれているか」が分かるよう、
	 * 枠の帯（トグルの隣）に出す現在のツリー選択名（接続名 / グループ名 /
	 * 「すべて」）。
	 */
	const treeSelectionLabel = $derived.by((): string => {
		if (treeFilter.type === 'connection') {
			const connectionId = treeFilter.id;
			return connections.find((c) => c.id === connectionId)?.name ?? 'すべて';
		}
		if (treeFilter.type === 'group') {
			const groupId = treeFilter.id;
			return groups.find((g) => g.id === groupId)?.name ?? 'すべて';
		}
		return 'すべて';
	});

	/** ツリーのノードが指す対象（`treeFilter` の形）。 */
	function treeTargetOf(data: ConnectionTreeNodeData): TreeFilter {
		if (data.kind === 'all') return { type: 'all' };
		if (data.kind === 'connection') return { type: 'connection', id: data.connection.id };
		return { type: 'group', id: data.group.id };
	}

	/**
	 * ツリー選択（`treeFilter`）を変える（#1179 PR3a から URL・未保存の確認を通す
	 * `requestView`）。開いていたタブは保つ（「すべて」は「タグ一覧」だけ）。
	 * **退避パネルの開閉には触れない** - 右クリック（`handleTreeContextMenu`）も
	 * ノード選択を伴うが、そちらでは閉じてはいけないため（#381 レビュー対応C、下記）。
	 * 未保存の確認でキャンセルされたら `false`（選択は変わらず、BantoTree は
	 * `selection` の制御で元の行へ戻る）。
	 */
	function applyTreeSelection(
		data: ConnectionTreeNodeData,
		options: { keyNavigation?: boolean } = {}
	): boolean {
		const target = treeTargetOf(data);
		return requestView({ target, tab: target.type === 'all' ? 'list' : activeTab }, options);
	}

	/**
	 * `ConnectionTree` の `onselect`。`navigation` は上下・Home・End・左右の
	 * キーでフォーカスが動いたことに選択が付いてきた場合（広幅のみ。狭幅は
	 * `selectionFollowsFocus=false` で、キーは選択を起こさない）。
	 */
	function handleTreeSelect(
		data: ConnectionTreeNodeData,
		{ navigation }: { navigation: boolean }
	): void {
		if (!applyTreeSelection(data, { keyNavigation: navigation })) return;
		// #378: 狭幅では「選んだ」時点（クリック・Space・Enter）で退避パネルを
		// 閉じる（`Sidebar.svelte` のリンククリックで `closeNav()` するのと同じ
		// 「閉じる契機」）。上下キーなどのフォーカス移動に付いてきた選択
		// （狭幅では起きない: `selectionFollowsFocus=false` なので、キーは
		// 目的の行までフォーカスだけを動かし、Enter・Space・クリックで選ぶ）。
		// **閉じるのはこの経路だけ** - 右クリック経路は下記参照。
		// #1253: 退避パネルは枠の帯から引き出した pane。戻すとフォーカスは帯のタブへ移る（部品）。
		if (treeDrawerOpen) dock.closeFlyout();
	}

	/**
	 * T19 S1-c（UX-33、docs/hub/banto-hub-t19-design.md「タグ登録の起点」、
	 * 2026-09-02 オーナー決定「グループ選択時に右画面を出し、そのグループに
	 * 対して登録する」）: 現在のツリー選択から、タグ登録操作（新規登録・
	 * 連続登録）のツールバーを出してよいか・対象グループは何かを決める。
	 * `null` は「すべて」ノード・接続ノード選択時（タグは必ずグループに
	 * 属するため登録先が一意に決まらない） - 判定ロジック自体は依存ゼロの
	 * 純関数 `resolveRegistrationTarget`（`tagOnboarding.ts`）に切り出して
	 * ユニットテスト済み。ここでは `treeFilter`/`groups`/`connections` を
	 * 渡すだけ。
	 */
	const registrationTarget = $derived.by((): RegistrationTarget | null =>
		resolveRegistrationTarget(treeFilter, groups, connections)
	);

	/**
	 * T18-2e（docs/hub/banto-hub-t18-design.md「T18-2e T13-3 移管」、
	 * docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-A）: ツリーの右クリック
	 * （`ConnectionTree`/`BantoTree` の `oncontextmenu` - マウス右クリックと
	 * `Shift+F10`/メニューキーの両方がここに集約される）から出す、階層に
	 * 応じたメニュー。常時表示の「新規登録」等の主操作
	 * （`openCreateDrawer`/上のツールバー）はそのまま残す - このメニューは
	 * それを置き換えない。
	 *
	 * T18-6d（TAG-UX-7、2026-08-27 オーナー決定）追記: T18-2e 時点は「作成」
	 * 1項目だけだったが、ここに「接続/グループの再設定・削除」を追加した
	 * （既存のタグ作成項目は壊さず同じメニューに項目を足す - 実装指示の
	 * 制約）。項目の種別・ラベル・対象 ID の決定自体は依存ゼロの純関数
	 * `resolveTreeContextMenuItems`（`tagTreeContextMenu.ts`）に委ね、ここは
	 * DOM 状態（メニューの表示位置・選択ノードの反映）と実行（Drawer 起動）
	 * だけを担う。
	 *
	 * T19 S1-a（docs/hub/banto-hub-t19-design.md §7.1「viewer ロールからの接続・
	 * グループ詳細の閲覧」）追記: 以前はこのハンドラ自体を `canWrite` の
	 * ときだけ `oncontextmenu` に配線していた（viewer は右クリックしても
	 * 何も起きなかった）。旧 `plc-connections`/`collection-groups` 画面の
	 * グリッドは全ロールが閲覧できていたのに対し、ツリー一本化後は viewer が
	 * `host`/`port` 等を見る手段が無くなる（設計 §7.1「必須」項目）ため、
	 * `oncontextmenu` は常時配線し、`canWrite` に応じて書き込み用メニュー
	 * （作成・再設定・削除）と viewer 向けメニュー（「詳細を表示」の1項目
	 * のみ）を切り替える判断自体は `resolveTreeContextMenuItemsForRole`
	 * （`tagTreeContextMenu.ts`、依存ゼロの純関数）へ切り出し済み - ここでは
	 * `canWrite` を渡すだけにして、分岐そのものを単体テストで固定できる
	 * ようにする（コードレビュー指摘、2026-09-02: E2E はローカル管理モードでは
	 * role 差を検証できないため、この分岐は単体テストが最終防衛線になる）。
	 * 書き込み権限がある利用者の挙動（メニュー内容・実行結果）は一切
	 * 変えていない。
	 */
	interface TreeContextMenuState {
		x: number;
		y: number;
		items: TreeContextMenuItemAction[];
		/** メニューを閉じたときにフォーカスを戻す元要素（開いた時点の `document.activeElement`）。 */
		triggerEl: HTMLElement | null;
	}
	let treeContextMenu: TreeContextMenuState | null = $state(null);

	/**
	 * 右クリックされたノードを選択状態にする - 「親（接続/グループ）は
	 * 選択ノードからプリセットする」（実装指示 T18-2e スコープ1点目）を、
	 * 既存の `registrationTarget`（T19 S1-c、`resolveRegistrationTarget` 経由、
	 * `openCreateDrawer` が使う）にそのまま乗せるため。T19 S1-a 以降、
	 * 書き込み権限がある利用者は
	 * `calc`/`mem` 配下でも常にメニューが出る（`resolveTreeContextMenuItems`
	 * が空配列を返すことは無くなった - 上の doc comment 参照）。メニューが
	 * 空になるのは viewer が「すべて」ノードを右クリックした場合のみ
	 * （`resolveReadOnlyTreeContextMenuItems` が閲覧対象無しとして `[]` を
	 * 返す）- その場合も選択だけは反映してメニューは出さない。
	 */
	function handleTreeContextMenu(
		data: ConnectionTreeNodeData,
		position: { x: number; y: number }
	): void {
		// #381 レビュー対応C: 選択は反映するが、**狭幅でも退避パネルは閉じない**
		// （#1253 から退避パネルは帯から引き出した pane。メニューは popover なので、
		// メニューへフォーカスが移っても部品は pane を戻さない - `TreeContextMenu`）
		// （`handleTreeSelect` ではなく `applyTreeSelection` を呼ぶ）。ここで
		// 閉じると、直後に `TreeContextMenu` が `triggerEl` として覚える
		// 「右クリックされたノード」が `inert`/`aria-hidden` になった左ペインの
		// 中に取り残され、メニューを閉じたときのフォーカス復帰先が死ぬ。
		// メニューはツリーの上に重なって出るので、開いたままで問題ない
		// （メニューの項目を選んで Drawer 等へ進む経路では、その Drawer が
		// パネルより手前に出る）。
		// #1179 PR3a: 未保存の確認でキャンセルされたらメニューも出さない（選択が
		// 変わっていないノードのメニューを出すと、項目の対象が食い違う）。
		if (!applyTreeSelection(data)) {
			treeContextMenu = null;
			return;
		}
		const items = resolveTreeContextMenuItemsForRole(data, canWrite);
		if (items.length === 0) {
			treeContextMenu = null;
			return;
		}
		const trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
		treeContextMenu = {
			x: position.x,
			y: position.y,
			items,
			triggerEl: trigger
		};
	}

	/**
	 * #381 レビュー対応11回目: 直近に右クリックしたツリーノード。メニューは項目を
	 * 選んだ直後にアンマウントされる（`TreeContextMenu.activate()`）ので、そこから
	 * 開いた Drawer/Modal が閉じるころには「開いた元」＝メニュー項目が DOM に
	 * 居ない。その代わりの戻し先として、ページ側でノードを覚えておく
	 * （`resolveDrawerFocusFallback`）。`$state` にしない（描画に使わない）。
	 *
	 * **紐付けは1回の開閉まで**（#381 レビュー対応14回目）: `activateTreeContextMenuAction`
	 * （メニュー経由で開く唯一の経路）でセットする。残したままだと、あとから
	 * グリッド行やツールバーで開いた Drawer の戻し先が消えたとき（選択中タグの
	 * 削除など）に、無関係な古いツリーノードへフォーカスが飛ぶ。
	 *
	 * **消すのは「次に開くとき」であって「閉じるとき」ではない**（#381 レビュー
	 * 対応16回目）: `Drawer`/`Modal` の戻しは `tick()` の後に `focusFallback()` を
	 * 呼ぶので、閉じる側で同期的に消すと「ノードはまだ在るのに戻せない」になる。
	 * 各 open 系関数が自分でクリアし、メニュー経由の
	 * `activateTreeContextMenuAction` だけが open のあとに紐付け直す。
	 * **紐付けるのは open 系関数が `true`（実際に開いた）を返したときだけ**
	 * （#381 レビュー対応17回目）- 未保存確認のキャンセルや別 Drawer による拒否で
	 * 開かなかった経路では、前の紐付けをそのまま保つ。
	 */
	let lastTreeMenuNodeEl: HTMLElement | null = null;

	/**
	 * #381 レビュー対応11回目: Drawer/Modal の `focusFallback`。右クリックした
	 * ノードが生きていればそれ、狭幅で退避パネルごと `inert` になっている等で
	 * 戻せないならツリーのトグル（`closeTreeContextMenu` の fallback と同じ要素）。
	 */
	function resolveDrawerFocusFallback(): HTMLElement | null {
		if (lastTreeMenuNodeEl && canRestoreFocusTo(lastTreeMenuNodeEl)) return lastTreeMenuNodeEl;
		// 狭幅はツリーのトグル（#1253 から左端の帯のタブ。ツリーは帯に戻すと隠れる）。
		// 広幅は常に在るツリー本体の先頭ノード（「すべて」）を返す（#381 レビュー
		// 対応16回目 - 削除で戻し先のノードごと消えたときに `<body>` へ落ちない
		// ため）。広幅でもツリーを畳んでいれば先頭ノードは戻せないのでトグルへ。
		const toggle = treeToggleElement();
		if (layoutNarrow && toggle) return toggle;
		const tree = document.querySelector<HTMLElement>('[role="tree"]');
		const first = tree ? (focusablesIn(tree)[0] ?? null) : null;
		if (first && canRestoreFocusTo(first)) return first;
		return toggle;
	}

	function closeTreeContextMenu(): void {
		// #381 レビュー対応13回目: **二重呼び出しでは何もしない。** メニューは
		// 「項目を選んだ」「Esc」「フォーカスが外れた（`focusout`）」の複数経路から
		// 閉じ、同じ操作で2回呼ばれることがある（Esc → 戻し先へフォーカスが移る →
		// それ自体が `focusout`）。2回目は `triggerEl` を失っているので、そのまま
		// 進むと fallback が走って**1回目に戻したフォーカスを奪う**。
		if (!treeContextMenu) return;
		const trigger = treeContextMenu.triggerEl;
		treeContextMenu = null;
		// #381 レビュー対応5回目: 戻り先（右クリックしたツリーノード）が
		// **`inert` の中に入っていることがある** - メニューを開いたまま広幅→狭幅へ
		// 変わると、退避パネルが閉じた状態で現れてノードごと不活性になる。その
		// ときはフォーカスを `<body>` へ落とさず、ツリーを開き直せるトグル
		// ボタンへ送る（`@banto/ui` の `layering.ts`）。
		restoreFocus(trigger, () => treeToggleElement()?.focus());
	}

	/**
	 * T18-6d: 接続/収集グループの管理 Drawer 状態。`ConnectionDrawer`/
	 * `CollectionGroupDrawer`（T18-6a/6b、自己完結部品）を、単独ページ
	 * （`/plc-connections`/`/collection-groups`）と全く同じ使い方でこの
	 * ページにも並べて開くだけ - このページ独自の接続/グループ CRUD 処理は
	 * 持たない。保存/削除成功時は既存の `reload()`（groups/connections/tags
	 * を1回で取り直す）をそのまま呼んで、ツリーと右ペインの一覧の両方に
	 * 反映する。
	 */
	let connectionDrawerOpen = $state(false);
	let connectionDrawerTarget: PlcConnection | null = $state(null);
	/** T18-6d: 「接続を削除」から開いた場合だけ `true`（下の doc comment 参照）。 */
	let connectionDrawerRequestDelete = $state(false);
	/**
	 * T19 S1-a（docs/hub/banto-hub-t19-design.md §7.1「viewer ロールからの接続・
	 * グループ詳細の閲覧」）: viewer の「詳細を表示」から開いた場合だけ
	 * `true`。`ConnectionDrawer` を読み取り専用モード（`readOnly` prop）で
	 * 開くためのフラグ - 書き込み系の open系関数（作成/再設定/削除）は
	 * すべて明示的に `false` を設定し、書き込み権限がある利用者の挙動を
	 * 変えない。
	 */
	let connectionDrawerReadOnly = $state(false);

	let groupDrawerOpen = $state(false);
	let groupDrawerTarget: CollectionGroup | null = $state(null);
	let groupDrawerPresetConnectionId: number | null = $state(null);
	/** T18-6d: 「収集グループを削除」から開いた場合だけ `true`（下の doc comment 参照）。 */
	let groupDrawerRequestDelete = $state(false);
	/** T19 S1-a: `connectionDrawerReadOnly` と同じ役割（`CollectionGroupDrawer` 用）。 */
	let groupDrawerReadOnly = $state(false);

	/**
	 * #381 レビュー対応7回目（8回目で「閉じる」→「開かせない」へ改めた）:
	 * **接続 Drawer と収集グループ Drawer を同時に出さない。** どちらも
	 * `Modal`/`Drawer`（z-index 900）で**同じ層**になる。`@banto/ui` v6.7.0 以降
	 * （`layering.ts::hasVisibleLayerAbove`）は同じ z の層を DOM の描画順で
	 * 区別するので、2つ開いても Esc・フォーカスが噛み合わなくなることはない。
	 * それでも**一度に開くダイアログは 1 つ**（UX の方針）とし、未保存の
	 * 入力ガードとフォーカストラップを持つ一過性のオーバーレイが重なって
	 * 競合するのを避ける。かつて `Modal`/`Drawer` はタブ移動を閉じ込めず、
	 * キーボードでツリーツールバーのもう一方のボタンへ到達して両方開ける経路が
	 * 実在した（その経路はフォーカストラップで塞がれている）。
	 *
	 * **2026-09-16 追補（#381 レビュー8回目・根本対策）**: `Drawer`/`Modal` に
	 * Tab の循環（フォーカストラップ、`@banto/ui` の `layering.ts`（`attachFocusTrap`））を入れたので、**通常は
	 * この状況に到達できない**（オーバーレイの裏の起動ボタンへ Tab で届かない）。
	 * このガードは**トラップをすり抜けた場合の保険**として残す - 到達経路は
	 * 起動ボタンだけとは限らず（プログラム的な `click` ディスパッチ等）、
	 * 「同時に2つ開く」ことの影響（下記）が大きいため。
	 *
	 * **相手を閉じるのではなく、こちらを開かせない。** 相手の未保存確認を通せない
	 * （`ConnectionDrawer`/`CollectionGroupDrawer` は dirty 判定を内部の `baseline`
	 * で持っていてページからは参照できない）ので、閉じる側に倒すと**入力途中の
	 * 内容が黙って消える** - #376 で塞いだ「未保存の誤爆クローズ」と同じ事故に
	 * なる。既に開いている側はそのまま残し、何も起きないように見えないよう案内の
	 * トーストを出す。タグ Drawer との関係（各 open系関数の `closeDrawer()`）は
	 * 変えない - そちらは `confirmDiscardIfNeeded()` を先に通していて安全。
	 *
	 * `true` を返したら呼び出し元は**何もせず return する**こと（トーストは
	 * ここで1回出す）。
	 */
	function blockedByOtherResourceDrawer(target: 'connection' | 'group'): boolean {
		const otherOpen = target === 'connection' ? groupDrawerOpen : connectionDrawerOpen;
		if (!otherOpen) return false;
		toastStore.push(
			'info',
			target === 'connection'
				? '先に開いている収集グループの設定を閉じてください'
				: '先に開いている PLC 接続の設定を閉じてください'
		);
		return true;
	}

	function openConnectionCreateDrawer(): boolean {
		if (blockedByOtherResourceDrawer('connection')) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer(); // タグ Drawer が開いていれば閉じる（同時に複数 Drawer を出さない）。
		connectionDrawerTarget = null;
		connectionDrawerRequestDelete = false;
		connectionDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		connectionDrawerOpen = true;
		return true;
	}

	function openConnectionEditDrawer(connectionId: number): boolean {
		if (focusSettingsFormFor('connection', connectionId)) return true;
		if (blockedByOtherResourceDrawer('connection')) return false;
		const target = connections.find((c) => c.id === connectionId);
		if (!target) return false; // 通常起きない（右クリック直後は必ず存在する）が、念のため無視する。
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		connectionDrawerTarget = target;
		connectionDrawerRequestDelete = false;
		connectionDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		connectionDrawerOpen = true;
		return true;
	}

	/**
	 * T19 S1-a: viewer の右クリック「詳細を表示」（`resolveReadOnlyTreeContextMenuItems`
	 * の `viewConnection`）から開く。`openConnectionEditDrawer` と対になる
	 * 読み取り専用版 - 対象が見つからない場合の無視、`confirmDiscardIfNeeded`
	 * （viewer は書き込み系フォームを開けないため通常は素通りする）、複数
	 * Drawer を同時に出さないための `closeDrawer()` は同じ考え方を踏襲する。
	 * virtual（calc/mem）接続でも制限しない（閲覧は書き込みと異なり特別扱い
	 * する理由が無い - `resolveReadOnlyTreeContextMenuItems` の doc comment
	 * と同じ理由）。
	 */
	function openConnectionViewDrawer(connectionId: number): boolean {
		if (focusSettingsFormFor('connection', connectionId)) return true;
		if (blockedByOtherResourceDrawer('connection')) return false;
		const target = connections.find((c) => c.id === connectionId);
		if (!target) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		connectionDrawerTarget = target;
		connectionDrawerRequestDelete = false;
		connectionDrawerReadOnly = true;
		lastTreeMenuNodeEl = null;
		connectionDrawerOpen = true;
		return true;
	}

	/**
	 * 「接続を削除」メニュー項目: `ConnectionDrawer` を再設定モードで開き、
	 * `requestDelete` で Drawer 側の既存 `handleDelete` を1回だけ呼ばせる -
	 * 確認ダイアログ・削除影響エラー（収集グループが参照している場合）の
	 * 扱いは `ConnectionDrawer.svelte::handleDelete` の実装をそのまま使い、
	 * ここでは独自の削除処理を持たない（実装指示の制約）。
	 */
	function openConnectionDeleteFlow(connectionId: number): boolean {
		if (blockedByOtherResourceDrawer('connection')) return false;
		const target = connections.find((c) => c.id === connectionId);
		if (!target) return false;
		// #1179 PR3a: 「設定」タブで同じ接続先を編集中なら、削除の前にその未保存を確かめる。
		if (isSettingsFormFor('connection', connectionId) && !requestDiscardSettingsForm()) {
			return false;
		}
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		connectionDrawerTarget = target;
		connectionDrawerRequestDelete = true;
		connectionDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		connectionDrawerOpen = true;
		return true;
	}

	function closeConnectionDrawer(): void {
		connectionDrawerOpen = false;
	}

	async function handleConnectionDrawerSaved(): Promise<void> {
		await reload();
	}

	async function handleConnectionDrawerDeleted(): Promise<void> {
		await reload();
	}

	/**
	 * T19 S1-a（docs/hub/banto-hub-t19-design.md §7.1「常時表示の『新規作成』
	 * 入口」）: ツリー上部の常設ボタン「収集グループを追加」から開く場合は
	 * 所属 PLC 接続を未選択のまま出す（旧 `collection-groups` 画面の常設
	 * ボタンと同じ挙動）。ツリーの接続ノード右クリック「収集グループを作成」
	 * （`resolveTreeContextMenuItems` の `createGroup`）は引き続き接続 ID を
	 * 渡してプリセットする - 呼び出し元によって挙動を変えるため、
	 * `presetConnectionId` は省略可能にした（既定 `null` = 未選択）。
	 */
	function openGroupCreateDrawer(presetConnectionId: number | null = null): boolean {
		if (blockedByOtherResourceDrawer('group')) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		groupDrawerTarget = null;
		groupDrawerPresetConnectionId = presetConnectionId;
		groupDrawerRequestDelete = false;
		groupDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		groupDrawerOpen = true;
		return true;
	}

	function openGroupEditDrawer(groupId: number): boolean {
		if (focusSettingsFormFor('group', groupId)) return true;
		if (blockedByOtherResourceDrawer('group')) return false;
		const target = groups.find((g) => g.id === groupId);
		if (!target) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		groupDrawerTarget = target;
		groupDrawerPresetConnectionId = null;
		groupDrawerRequestDelete = false;
		groupDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		groupDrawerOpen = true;
		return true;
	}

	/**
	 * T19 S1-a: viewer の右クリック「詳細を表示」（`viewGroup`）から開く。
	 * `openConnectionViewDrawer` と対になる読み取り専用版 - virtual 接続
	 * （calc/mem）配下のグループでも制限しない。
	 */
	function openGroupViewDrawer(groupId: number): boolean {
		if (focusSettingsFormFor('group', groupId)) return true;
		if (blockedByOtherResourceDrawer('group')) return false;
		const target = groups.find((g) => g.id === groupId);
		if (!target) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		groupDrawerTarget = target;
		groupDrawerPresetConnectionId = null;
		groupDrawerRequestDelete = false;
		groupDrawerReadOnly = true;
		lastTreeMenuNodeEl = null;
		groupDrawerOpen = true;
		return true;
	}

	/**
	 * 「収集グループを削除」メニュー項目: `openConnectionDeleteFlow` と同じ
	 * 考え方 - `CollectionGroupDrawer` を再設定モードで開き、`requestDelete`
	 * で既存の `handleDelete`（タグが参照している場合の Validation エラーを
	 * 含む）を1回だけ呼ばせる。
	 */
	function openGroupDeleteFlow(groupId: number): boolean {
		if (blockedByOtherResourceDrawer('group')) return false;
		const target = groups.find((g) => g.id === groupId);
		if (!target) return false;
		// #1179 PR3a: 「設定」タブで同じグループを編集中なら、削除の前にその未保存を確かめる。
		if (isSettingsFormFor('group', groupId) && !requestDiscardSettingsForm()) return false;
		if (!confirmDiscardIfNeeded()) return false;
		closeDrawer();
		groupDrawerTarget = target;
		groupDrawerPresetConnectionId = null;
		groupDrawerRequestDelete = true;
		groupDrawerReadOnly = false;
		lastTreeMenuNodeEl = null;
		groupDrawerOpen = true;
		return true;
	}

	function closeGroupDrawer(): void {
		groupDrawerOpen = false;
	}

	async function handleGroupDrawerSaved(): Promise<void> {
		await reload();
	}

	async function handleGroupDrawerDeleted(): Promise<void> {
		await reload();
	}

	/**
	 * `createTag` はこのページ自身が持つ create Drawer を、右クリックされた
	 * グループへプリセットした状態で開く - `handleTreeContextMenu` が既に
	 * `treeFilter` をそのグループへ合わせているので、`openCreateDrawer()`
	 * （`registrationTarget`/`resolveRegistrationTarget` 経由で選択中ノードから
	 * 対象グループを確定する T19 S1-c ロジック）をそのまま呼ぶだけでよい
	 * （T18-2e から関数の呼び出し方自体は無改変）。
	 * 接続/グループの作成・再設定・削除（T18-6d 追加分）は、いずれも
	 * `ConnectionDrawer`/`CollectionGroupDrawer` を対応するモードで開く
	 * 上記の open系/Flow系関数へ振り分けるだけで、独自の CRUD ロジックは持たない。
	 * `viewConnection`/`viewGroup`（T19 S1-a 追加分、viewer 向け）も同じ
	 * Drawer を `readOnly` モードで開く `openConnectionViewDrawer`/
	 * `openGroupViewDrawer` へ振り分けるだけ - 新しい画面や別実装は持たない。
	 */
	function activateTreeContextMenuAction(action: TreeContextMenuItemAction): void {
		// #381 レビュー対応14回目: **メニュー経由で開いたときだけ**、戻し先として
		// 右クリックしたノードを紐付ける（下の open系関数は各自
		// `lastTreeMenuNodeEl` をクリアするので、セットは呼び出しの後）。
		const node = treeContextMenu?.triggerEl ?? null;
		let opened = false;
		switch (action.kind) {
			case 'createTag':
				// #1179 PR3a: 右ペイン（タグの詳細）は「タグ一覧」のときだけ出す（「設定」
				// タブへ移ると閉じる、の裏返し）。「設定」タブからは先に「タグ一覧」へ戻す。
				if (activeTab === 'settings' && !requestView({ target: treeFilter, tab: 'list' })) break;
				opened = openCreateDrawer();
				break;
			case 'createConnection':
				opened = openConnectionCreateDrawer();
				break;
			case 'createGroup':
				// S3: postgres（DB Source）接続配下でも通常どおり Drawer を開く
				// - S1 の disabled ガード（`action.disabled`）は撤去済み
				// （`tagTreeContextMenu.ts`参照）。
				opened = openGroupCreateDrawer(action.connectionId);
				break;
			case 'reconfigureConnection':
				opened = openConnectionEditDrawer(action.connectionId);
				break;
			case 'deleteConnection':
				opened = openConnectionDeleteFlow(action.connectionId);
				break;
			case 'reconfigureGroup':
				opened = openGroupEditDrawer(action.groupId);
				break;
			case 'deleteGroup':
				opened = openGroupDeleteFlow(action.groupId);
				break;
			case 'viewConnection':
				opened = openConnectionViewDrawer(action.connectionId);
				break;
			case 'viewGroup':
				opened = openGroupViewDrawer(action.groupId);
				break;
		}
		// #381 レビュー対応17回目: **実際に開けたときだけ**紐付ける。未保存確認の
		// キャンセル（`confirmDiscardIfNeeded`）や、別の resource Drawer が開いて
		// いることによる拒否（`blockedByOtherResourceDrawer`）で開かなかった場合に
		// 紐付けると、**後で別の Drawer を閉じたときに無関係なノードへフォーカスが
		// 戻る**。開けなかった経路では前の状態をそのまま保つ（open 系関数は自分が
		// 開くときにだけ `lastTreeMenuNodeEl` をクリアする）。
		if (opened) lastTreeMenuNodeEl = node;
	}

	/*
	 * T18-2d の `/tags?groupId=` の受け側は #1179 PR3a で `?target=group:<id>`
	 * （`#lib/banto/tagsView.ts`）に置き換えた。旧い形は受け付けない（オーナー方針
	 * 「破壊的変更してよい」）。
	 */

	/** ツリーで選んだ範囲のタグ（検索の前）。 */
	const scopedTags = $derived.by((): Tag[] => {
		const list = visibleTags;
		if (treeFilter.type === 'group') {
			const groupId = treeFilter.id;
			return list.filter((t) => t.collectionGroupId === groupId);
		} else if (treeFilter.type === 'connection') {
			const connectionId = treeFilter.id;
			const groupIds = new Set(
				groups.filter((g) => g.plcConnectionId === connectionId).map((g) => g.id)
			);
			return list.filter((t) => groupIds.has(t.collectionGroupId));
		}
		return list;
	});

	/** 範囲の中の、「以前の設定で読み取り専用」のタグの件数（グループごと。一覧の順）。 */
	const markedGroups = $derived.by(() => {
		const counts = new Map<number, number>();
		for (const { collectionGroupId: id } of scopedTags.filter(hasClearableMark)) {
			counts.set(id, (counts.get(id) ?? 0) + 1);
		}
		return groups
			.filter((g) => counts.has(g.id))
			.map((g) => ({
				id: g.id,
				name: g.name,
				connectionName: connections.find((c) => c.id === g.plcConnectionId)?.name ?? '',
				count: counts.get(g.id) ?? 0
			}));
	});
	const markedLabel = $derived(
		`${READ_ONLY_MARK_LABEL} ${markedGroups.reduce((sum, g) => sum + g.count, 0)} 件`
	);

	function openGroupSettings(id: number): void {
		requestView({ target: { type: 'group', id }, tab: 'settings' });
	}

	const filteredTags = $derived.by((): Tag[] => {
		let list = scopedTags;
		const q = searchQuery.trim().toLowerCase();
		if (q !== '') {
			// #1255: 旧タグモニタは外部名で検索できた。ログや SDK に出る完全な外部名
			// （`接続.グループ.タグ`）を貼っても絞れるようにする。
			list = list.filter(
				(t) =>
					t.name.toLowerCase().includes(q) ||
					t.address.toLowerCase().includes(q) ||
					externalNameForTag(t).toLowerCase().includes(q)
			);
		}
		return list;
	});

	/**
	 * T18-3e: BantoGrid に渡す実際の行。保存前の保留編集を可視化するため、
	 * `filteredTags` に保留中の上書きをローカルに重ねる（実装指示「保留中は
	 * グリッド表示に反映する工夫」）。BantoGrid 自身は `rows` を書き換えない
	 * ので、これをしないと `onCellEdit` の commit 完了直後にセルが元の値へ
	 * 見た目上「戻って」しまう（チェックボックスをオンにした直後にオフへ
	 * 戻って見える等、実運用上ほぼバグにしか見えないため上書き表示にした）。
	 */
	const gridDisplayRows = $derived(
		pendingCellOverridesById.size === 0
			? filteredTags
			: filteredTags.map((t) => applyTagCellOverrides(t, pendingCellOverridesById.get(t.id)))
	);

	// --- T11-1: 連続登録 (docs/archive/ux-plan.md §3) ------------------------------
	//
	// 名前パターン・開始番号・開始アドレス・点数・共通設定から
	// `computeContinuousTags`（#lib/banto/continuousRegistration.ts。アドレスは REST で計算）
	// でプレビュー行を組み立て、確認後に一括 API を叩く。連続登録は PLC
	// アドレスを前提とする機能のため tagKind は常に 'plc'（TagInput 側の
	// 既定と同じ、フォーム自体に種別選択は出さない）。
	//
	// T19 S1-b（UX-35、docs/hub/banto-hub-t19-design.md §2「名前パターンの既定を
	// デバイス名から導出・開始番号は入力不要」、2026-09-02 オーナー決定）:
	// `namePattern`/`startNumber` はもう固定の初期値（旧 `temp{n}`/`1`）を
	// 持たず空で始め、開始アドレス欄の入力に追従して
	// `nextNamePatternOnParsed`/`nextStartNumberOnParsed`
	// （touched 追跡方式、`#lib/banto/tagNamePrefill.ts::
	// nextTagNameOnAddressChange` と同じ設計）でプリフィルする。

	function blankContinuousForm(): ContinuousFormState {
		return {
			collectionGroupId: '',
			namePattern: '',
			startNumber: '',
			startAddress: '',
			count: '1',
			dataType: 'i16',
			stringLength: '',
			stringEncoding: 'utf8',
			unit: '',
			decimals: '0',
			rawLo: '',
			rawHi: '',
			engLo: '',
			engHi: '',
			enabled: true
		};
	}

	let continuousForm = $state(blankContinuousForm());
	/** T18-1（TAG-UX-C 一部）: `createBaseline` と同じ役割、連続登録版。 */
	let continuousBaseline: ContinuousFormState = blankContinuousForm();

	/**
	 * T19 S1-b（UX-35）: 名前パターン欄・開始番号欄をユーザーが直接編集した
	 * 合図。`createNameTouched`（`tagNamePrefill.ts` 参照）と同じ役割 -
	 * 立っている間は開始アドレス入力に追従させない。
	 *
	 * **`openContinuousDrawer` では false へ戻さない**: 連続登録フォーム
	 * 自体（`continuousForm`）は Drawer を閉じて開き直しても値を保持する
	 * 既存の挙動（`openContinuousDrawer` が `continuousBaseline` だけ
	 * 差し替え、`continuousForm` はリセットしない — 下の関数のコメント
	 * 参照）に合わせ、ここも同じタイミング（一括登録が成功して
	 * `continuousForm` 自体が空へ戻る `handleApplyContinuous`）でのみ
	 * `false` に戻す。Drawer を閉じただけで touched をリセットすると、
	 * 「ユーザーが編集した名前パターンが残っているのに、次に開いたときの
	 * 最初のアドレス編集で黙って上書きされる」という事故が起きるため。
	 */
	let continuousNamePatternTouched = $state(false);
	let continuousStartNumberTouched = $state(false);

	/**
	 * T19 S1-b（UX-36、単票フォームの `createDetailOpen`/`editDetailOpen` と
	 * 同じ考え方）: 連続登録フォームの「表示・スケーリング」の
	 * 開閉状態（「しきい値」は #533 で外した - Hub はしきい値を持たない）。既定は閉じた状態（design「既定は閉じた状態」）。連続登録は
	 * フィールド単位のサーバーエラーを持たない（検証結果はプレビュー
	 * テーブルの行単位エラー）ため、単票フォームのような「エラー時に自動
	 * 展開」は無い。
	 */
	let continuousDetailOpen: { display: boolean } = $state({
		display: false
	});

	/** 入力が変わるたびに再計算される、適用前プレビュー(設計「適用前にプレビュー表示」)。
	 *
	 * パラメータ組み立て自体（`form.count` 等の number|null 混入への対応、
	 * TAG-P0-1）は `#lib/banto/continuousRegistration.ts` の
	 * {@link buildContinuousParams} に切り出してある。 */
	let continuousPreview = $state<ContinuousRegistrationResult | null>(null);
	let continuousPreviewSeq = 0;
	/** 対象グループの接続（数値の `$derived` にして、一覧の再読み込みで effect が再実行されないようにする）。 */
	const continuousConnectionId = $derived(
		connectionForGroupId(continuousForm.collectionGroupId)?.id
	);
	/** 入力の中身が変わったときだけ再計算する（操作の後の `reload()` による一覧の付け替えでは変わらない）。 */
	const continuousParamsKey = $derived.by(() => {
		const params = buildContinuousParams(continuousForm);
		return params ? JSON.stringify(params) : null;
	});

	/**
	 * R2b-6d-2a: アドレスの計算は `POST /api/tags/offset-addresses`（`unit: "points"`、全件を 1 回）。
	 * 入力に追従して呼ぶので 300ms 待ってから呼び、古い応答は世代番号で捨てる。結果が届くまで
	 * プレビューは空（古い入力のプレビューから登録させない）。
	 */
	$effect(() => {
		const seq = ++continuousPreviewSeq;
		const key = continuousParamsKey;
		const connectionId = continuousConnectionId;
		continuousPreview = null;
		if (key === null) return;
		const params = untrack(() => buildContinuousParams(continuousForm));
		if (params === null) return;
		if (connectionId === undefined) {
			continuousPreview = { ok: false, error: '収集グループの接続が見つかりません。' };
			return;
		}
		const timer = setTimeout(() => {
			void computeContinuousTags(params, connectionId).then((result) => {
				if (seq === continuousPreviewSeq) continuousPreview = result;
			});
		}, 300);
		return () => clearTimeout(timer);
	});

	let continuousPrefillSeq = 0;
	/**
	 * R2b-6d-2a（設計 §7.1）: 開始アドレスから名前パターン・開始番号の既定を導出する。導出は
	 * `parse-addresses` の結果（`canonical`・`area`・`index`）から（`continuousRegistration.ts`）。
	 * 欄をユーザーが直接編集したら追従しない（touched 追跡）。通信の失敗では欄に触れない。
	 */
	$effect(() => {
		const seq = ++continuousPrefillSeq;
		const address = continuousForm.startAddress.trim();
		const connectionId = continuousConnectionId;
		const dataType = continuousForm.dataType;
		const stringLength =
			dataType === 'string'
				? Math.max(1, parseOptionalNumber(continuousForm.stringLength) ?? 1)
				: undefined;
		const apply = (parsed: ParsedAddress | undefined) => {
			if (seq !== continuousPrefillSeq) return;
			untrack(() => {
				const nextPattern = nextNamePatternOnParsed(address, parsed, continuousNamePatternTouched);
				if (nextPattern !== null) continuousForm.namePattern = nextPattern;
				const nextStart = nextStartNumberOnParsed(address, parsed, continuousStartNumberTouched);
				if (nextStart !== null) continuousForm.startNumber = nextStart;
			});
		};
		if (address === '' || connectionId === undefined) {
			apply(undefined);
			return;
		}
		const timer = setTimeout(() => {
			// 型によって通る形が違う（ビット型は `D100` を断ることがある）ので、選択中の型で通らなければ u16 でも試す。
			const probe = (type: TagDataType): ParseAddressItem => ({
				tagKind: 'plc',
				address,
				dataType: type,
				stringLength: type === 'string' ? stringLength : undefined
			});
			const items = dataType === 'u16' ? [probe(dataType)] : [probe(dataType), probe('u16')];
			parseTagAddresses(connectionId, items).then(
				(results) => apply(results.find((r) => r.ok) ?? results[0]),
				() => {
					// 通信の失敗では名前・番号の欄に触れない。
				}
			);
		}, 300);
		return () => clearTimeout(timer);
	});

	const continuousTagsJson = $derived(
		continuousPreview?.ok ? JSON.stringify(continuousPreview.tags) : null
	);

	// dry-run 検証(サーバー側チェック — 既存タグとの重複名等、クライアント
	// 側のプレビューだけでは分からないもの)の鮮度をフォームの現在値と突き
	// 合わせる。フォームを1文字でも変えたら「登録」は無効化し、再検証を促す。
	let validatedTagsJson = $state<string | null>(null);
	let validationResult = $state<BatchTagsResult | null>(null);
	let validating = $state(false);
	let applyingContinuous = $state(false);

	const continuousValidatedFresh = $derived(
		continuousTagsJson !== null &&
			continuousTagsJson === validatedTagsJson &&
			validationResult?.ok === true
	);

	function invalidateContinuousValidation(): void {
		validatedTagsJson = null;
		validationResult = null;
	}

	async function handleValidateContinuous(): Promise<void> {
		if (!continuousPreview?.ok) return;
		validating = true;
		try {
			const checkedJson = continuousTagsJson;
			const result = await createTagsBatch(continuousPreview.tags, true);
			if (result.ok) newlyWritableOf(result);
			validationResult = result;
			validatedTagsJson = checkedJson;
			if (result.ok) {
				toastStore.push('success', `検証OK: ${result.count}件登録できます`);
			} else {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateContinuousValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			validating = false;
		}
	}

	async function handleApplyContinuous(): Promise<void> {
		if (!continuousPreview?.ok || !continuousValidatedFresh) return;
		applyingContinuous = true;
		try {
			const result = await createTagsBatch(
				continuousPreview.tags,
				false,
				newlyWritableOf(validationResult).confirmation
			);
			validationResult = result;
			if (result.ok) {
				toastStore.push('success', `${result.count}件登録しました`);
				// T18-4c: 連続登録は対象グループが単一に確定しているため
				// group 絞りだけ渡す（対象タグ数が多くなりうるため focus は
				// 省略 - 実装指示どおりの妥協）。フォームをリセットする前に
				// 読む必要がある。
				confirmCtaHref = tagsFocusHref({ groupId: Number(continuousForm.collectionGroupId) });
				continuousForm = blankContinuousForm();
				continuousBaseline = blankContinuousForm();
				// T19 S1-b（UX-35）: フォームが空へ戻るのに合わせ、touched も
				// 戻す（上の宣言のコメント参照）— そうしないと次回の開始
				// アドレス入力がプリフィルされなくなる。
				continuousNamePatternTouched = false;
				continuousStartNumberTouched = false;
				continuousDetailOpen = { display: false };
				invalidateContinuousValidation();
				await reload();
			} else {
				toastStore.push('error', '一部の行でエラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			await handleTagSaveError(err, invalidateContinuousValidation);
		} finally {
			applyingContinuous = false;
		}
	}

	// --- T20 ②a 構造体タグ登録 (docs/hub/banto-hub-t20-design.md §3.2、
	// 2026-09-04 オーナー決定「テンプレートの永続保存は不要」「自動割付・
	// 手動割付の両方を実装」) ------------------------------------------------
	//
	// 連続登録が「1タグをN連番」なのに対し、構造体登録は「複数の異なる
	// フィールド」を1つのベースアドレスから連続ワード領域へ割り付ける
	// （自動割付）か、各フィールドのアドレスを個別指定する（手動割付）。
	// 割付・衝突検出はすべて依存ゼロの純関数（#lib/banto/structRegistration.ts）
	// に切り出してあり、ここはフォーム状態と `createTagsBatch` への配線のみ。

	interface StructFieldFormRow {
		/** `{#each structForm.fields as field (field.id)}` のキー専用の不変
		 * 値（表示・送信データには使わない）。行削除で配列の途中が抜けても
		 * 他の行の id は変わらないため、Svelte が行を再利用せず、入力中の
		 * カーソル位置・IME 変換状態が別の行に化けない（レビュー指摘②）。 */
		id: number;
		name: string;
		dataType: TagDataType;
		/** `dataType === 'string'` のときのみ使う（number input 由来）。 */
		stringLength: string;
		/** `dataType === 'string'` のときのみ使う（select 由来）。既定 `'utf8'`。 */
		stringEncoding: StringEncoding;
		/** 手動割付モードのときのみ使う。 */
		address: string;
	}

	/**
	 * 新規行発行用のカウンタ。`id: 0` は「まっさらな1行」専用の固定値として
	 * 予約し、通し番号は 1 から使う（`addStructField` 参照）。
	 *
	 * 固定値にしているのは、`blankStructForm()` が `structForm`/
	 * `structBaseline` それぞれで独立に呼ばれる（`openStructDrawer` や
	 * 登録成功後のリセット）ため - もし毎回カウンタで採番すると、中身が
	 * 空で見た目上まったく同じ1行でも id だけが食い違い、`isFormDirty`
	 * （JSON.stringify 比較）が「開いた直後なのに変更あり」と誤判定して
	 * しまう（`isDrawerDirty`/`confirmDiscardIfNeeded` 参照）。
	 */
	let nextStructFieldRowId = 1;

	function blankStructFieldRow(id: number = 0): StructFieldFormRow {
		return { id, name: '', dataType: 'i16', stringLength: '', stringEncoding: 'utf8', address: '' };
	}

	interface StructFormState {
		collectionGroupId: string;
		mode: 'auto' | 'manual';
		/** 自動割付モードのときのみ使う。 */
		baseAddress: string;
		enabled: boolean;
		fields: StructFieldFormRow[];
	}

	function blankStructForm(): StructFormState {
		return {
			collectionGroupId: '',
			mode: 'auto',
			baseAddress: '',
			enabled: true,
			fields: [blankStructFieldRow()]
		};
	}

	let structForm = $state(blankStructForm());
	/** T18-1（TAG-UX-C 一部）と同じ役割、構造体登録版。 */
	let structBaseline: StructFormState = blankStructForm();

	function addStructField(): void {
		structForm.fields.push(blankStructFieldRow(nextStructFieldRowId++));
	}

	/** 最低1行は残す — 0行だと `allocateStructFields`/`manualStructRows` が
	 * 即エラーになるだけで UI 上の意味が無いため。 */
	function removeStructField(index: number): void {
		if (structForm.fields.length <= 1) return;
		structForm.fields.splice(index, 1);
	}

	/**
	 * T19 S1-c（UX-33）と同じ理由・同じ挙動 - `openContinuousDrawer` 参照。
	 * 構造体登録も PLC アドレスの算術前提の機能のため、対象は
	 * `registrationTarget.supportsContinuous` なグループに限る。
	 */
	function openStructDrawer(): boolean {
		if (!confirmDiscardIfNeeded()) return false;
		structBaseline = blankStructForm();
		editConflict = null;
		if (registrationTarget !== null && registrationTarget.supportsContinuous) {
			structForm.collectionGroupId = String(registrationTarget.groupId);
		}
		lastTreeMenuNodeEl = null;
		drawerMode = 'struct';
		return true;
	}

	/** 入力に追従して再計算される、割付前プレビュー本体（下の effect が埋める）。 */
	let structAllocation = $state<StructAllocationResult | null>(null);
	/** フィールド間・既存タグとのアドレス／名前衝突（クライアント側の先取り
	 * チェック - 最終判定はサーバー側 dry-run/実登録）。`structAllocation` と同時に更新する。 */
	let structCollisions = $state<StructCollision[]>([]);
	let structComputeSeq = 0;
	/** 対象グループの接続（数値の `$derived`。一覧の再読み込みで effect が再実行されないようにする）。 */
	const structConnectionId = $derived(connectionForGroupId(structForm.collectionGroupId)?.id);

	function structFieldsFromForm(): StructField[] {
		return structForm.fields.map((f) => ({
			name: f.name,
			dataType: f.dataType,
			stringLength: f.dataType === 'string' ? (parseOptionalNumber(f.stringLength) ?? null) : null,
			stringEncoding: f.dataType === 'string' ? f.stringEncoding : null,
			address: structForm.mode === 'manual' ? f.address : undefined
		}));
	}

	/** 入力の中身が変わったときだけ再計算する（操作の後の `reload()` による一覧の付け替えでは変わらない）。 */
	const structInputKey = $derived(
		structForm.collectionGroupId === ''
			? null
			: JSON.stringify([
					structForm.collectionGroupId,
					structForm.mode,
					structForm.baseAddress,
					structFieldsFromForm()
				])
	);

	/** 対象グループの既存タグの内容（別のクライアントの追加・移動・削除・書き換えで変わる）。 */
	const structExistingKey = $derived(
		structForm.collectionGroupId === ''
			? null
			: existingTagsKey(tags, new Set([Number(structForm.collectionGroupId)]))
	);

	/**
	 * R2b-6d-2a: 割付・衝突検出の計算はドライバに任せる（`structRegistration.ts`。ベースの検証と
	 * ワード数は `parse-addresses`、フィールドのアドレスは `offset-addresses`（`unit: "words"`）、
	 * 既存タグの占有は `parse-addresses`）。入力に追従して呼ぶので 300ms 待ってから呼び、古い応答は
	 * 世代番号で捨てる。結果が届くまでプレビューは空（古い入力のプレビューから登録させない）。
	 */
	$effect(() => {
		const seq = ++structComputeSeq;
		const key = structInputKey;
		void structExistingKey;
		const connectionId = structConnectionId;
		structAllocation = null;
		structCollisions = [];
		if (key === null) return;
		if (connectionId === undefined) {
			structAllocation = { ok: false, error: '収集グループの接続が見つかりません。' };
			return;
		}
		const mode = untrack(() => structForm.mode);
		const baseAddress = untrack(() => structForm.baseAddress);
		const groupId = untrack(() => Number(structForm.collectionGroupId));
		const fields = untrack(() => structFieldsFromForm());
		const timer = setTimeout(() => {
			void (async () => {
				const allocation =
					mode === 'auto'
						? await allocateStructFields(connectionId, baseAddress, fields)
						: await manualStructRows(connectionId, fields);
				if (seq !== structComputeSeq) return;
				if (!allocation.ok) {
					structAllocation = allocation;
					return;
				}
				try {
					const existingTags = untrack(() => tags).filter((t) => t.collectionGroupId === groupId);
					const spans = await fetchExistingSpans(existingTags, () => connectionId);
					if (seq !== structComputeSeq) return;
					structCollisions = detectStructAddressCollisions(
						allocation.rows,
						existingTags.map((t) => ({
							name: t.name,
							collectionGroupId: t.collectionGroupId,
							span: spans.get(t.id) ?? null
						})),
						groupId
					);
					structAllocation = allocation;
				} catch (err) {
					// 既存タグの占有を確認できないまま「衝突なし」にしない。
					if (seq !== structComputeSeq) return;
					structAllocation = {
						ok: false,
						error: `既存タグのアドレスを確認できませんでした（${errorMessage(err)}）。`
					};
				}
			})();
		}, 300);
		return () => clearTimeout(timer);
	});

	const structTagInputs: TagInput[] | null = $derived(
		structAllocation?.ok
			? structRowsToTagInputs(structAllocation.rows, {
					collectionGroupId: Number(structForm.collectionGroupId),
					enabled: structForm.enabled
				})
			: null
	);

	const structTagsJson = $derived(structTagInputs ? JSON.stringify(structTagInputs) : null);

	// dry-run 検証の鮮度管理は連続登録と同じ方式（`continuousValidatedFresh`
	// 参照）。加えて、クライアント側で衝突を検出している間は検証OKでも
	// 登録を許可しない（衝突は必ずどちらか一方を直してもらう「拒否」扱い、
	// 設計 §3.2「重なる場合に警告/拒否」）。
	let structValidatedTagsJson = $state<string | null>(null);
	let structValidationResult = $state<BatchTagsResult | null>(null);
	let structValidating = $state(false);
	let applyingStruct = $state(false);

	const structValidatedFresh = $derived(
		structTagsJson !== null &&
			structTagsJson === structValidatedTagsJson &&
			structValidationResult?.ok === true &&
			structCollisions.length === 0
	);

	function invalidateStructValidation(): void {
		structValidatedTagsJson = null;
		structValidationResult = null;
	}

	async function handleValidateStruct(): Promise<void> {
		if (!structTagInputs || structCollisions.length > 0) return;
		structValidating = true;
		try {
			const checkedJson = structTagsJson;
			const result = await createTagsBatch(structTagInputs, true);
			if (result.ok) newlyWritableOf(result);
			structValidationResult = result;
			structValidatedTagsJson = checkedJson;
			if (result.ok) {
				toastStore.push('success', `構造体タグの検証OK: ${result.count}件登録できます`);
			} else {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateStructValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			structValidating = false;
		}
	}

	async function handleApplyStruct(): Promise<void> {
		if (!structTagInputs || !structValidatedFresh) return;
		applyingStruct = true;
		try {
			const result = await createTagsBatch(
				structTagInputs,
				false,
				newlyWritableOf(structValidationResult).confirmation
			);
			structValidationResult = result;
			if (result.ok) {
				toastStore.push('success', `構造体タグを${result.count}件登録しました`);
				confirmCtaHref = tagsFocusHref({ groupId: Number(structForm.collectionGroupId) });
				structForm = blankStructForm();
				structBaseline = blankStructForm();
				invalidateStructValidation();
				await reload();
				// 実装指示: 「成功で一覧 reload()・パネルを閉じる・成功トースト」
				// - 連続登録（フォームを空にして開いたままにする）とは異なり、
				// 構造体登録は成功時に Drawer 自体を閉じる。
				closeDrawer();
			} else {
				toastStore.push('error', '一部の行でエラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			await handleTagSaveError(err, invalidateStructValidation);
		} finally {
			applyingStruct = false;
		}
	}

	// --- T11-2/T18-3d: CSV エクスポート/インポート
	// (docs/archive/ux-plan.md §3, docs/hub/banto-hub-t18-design.md「T18-3d CSV
	// 新規/更新分離＋テンプレート」) -------------------------------------
	//
	// エクスポートはこのページが Blob/DOM 操作を担当し（`#lib/banto/tagCsv.ts`
	// はブラウザ API に依存しない純関数のまま保つ）、インポートは連続登録と
	// 同じ「プレビュー → 検証(dry-run) → 登録」の2段階フローを踏襲する。
	// T18-3d でモードを「新規追加(create)」「既存更新(update)」に分離した -
	// 新規追加は既存どおり `createTagsBatch`、既存更新は
	// `#lib/banto/tagCsvDiff.ts::classifyCsvUpdate` で分類してから
	// `updateTagsBatch`（changed 行のみ）を叩く。

	/** ローカル日付での `banto-hub-tags-YYYY-MM-DD.csv`（設計: ux-plan.md §3）。 */
	function csvExportFilename(): string {
		const now = new Date();
		const y = now.getFullYear();
		const m = String(now.getMonth() + 1).padStart(2, '0');
		const d = String(now.getDate()).padStart(2, '0');
		return `banto-hub-tags-${y}-${m}-${d}.csv`;
	}

	/**
	 * CSV テキストをファイルとしてダウンロードする共通ヘルパー（T18-3d、
	 * エクスポート/テンプレート DL/エラー行 DL の3箇所で使う同一パターンを
	 * 集約しただけ - 挙動は既存の `handleExportCsv` と同じ）。
	 */
	function downloadCsvText(csv: string, filename: string): void {
		const blob = new Blob([csv], { type: 'text/csv;charset=utf-8' });
		const url = URL.createObjectURL(blob);
		const a = document.createElement('a');
		a.href = url;
		a.download = filename;
		a.click();
		URL.revokeObjectURL(url);
	}

	/**
	 * T18-3d「出力範囲（全件/絞り込み/選択行）」。既定は既存挙動どおり全件。
	 */
	let csvExportScope: 'all' | 'filtered' | 'selected' = $state('all');

	/**
	 * 閲覧者でも実行可（`canWrite` でガードしない — 設定のバックアップ/
	 * レビューは読み取り専用の操作のため）。BOM は `exportTagsCsv` が
	 * 既に埋め込み済みなのでここで二重に付けない。
	 */
	function handleExportCsv(): void {
		const source =
			csvExportScope === 'selected'
				? selectedTags
				: csvExportScope === 'filtered'
					? filteredTags
					: visibleTags;
		const csv = exportTagsCsv(source, connections, groups);
		downloadCsvText(csv, csvExportFilename());
	}

	/** T18-3d テンプレート DL: 列ヘッダのみの空 CSV（そのまま埋めて再アップロードできる形）。 */
	function handleDownloadCsvTemplate(): void {
		downloadCsvText(buildTagCsvTemplate(), 'banto-hub-tags-template.csv');
	}

	/** T18-3d インポートモード。既定は既存挙動と同じ「新規追加」。 */
	let csvMode: 'create' | 'update' = $state('create');

	let csvFileInputEl: HTMLInputElement | undefined = $state();
	let csvParseResult: ImportTagsCsvResult | null = $state(null);
	/**
	 * アップロードした CSV の生セル（`parseCsv` 直後、`parseTagsCsv` の
	 * バリデーション前）。T18-3d のエラー CSV 再 DL
	 * （{@link buildErrorRowsCsv} の `original` 列）を組み立てるために
	 * `lineNumber - 1` でこの配列を引く（`parseTagsCsv` の
	 * `ParsedCsvTagRow.lineNumber`/`CsvRowError.lineNumber` と同じ
	 * 「ヘッダ=1・最初のデータ行=2」の契約 — `parseCsv` が返す行配列は
	 * ヘッダを含む0起点なので `lineNumber - 1` が対応する行になる）。
	 */
	let csvRawTable: string[][] | null = $state(null);
	/** T18-3d: `checkCsvSizeLimit` で拒否された（解析すらしていない）ときのメッセージ。 */
	let csvSizeError: string | null = $state(null);
	/** T18-3d: `checkCsvRowLimit` で拒否されたときのメッセージ。 */
	let csvRowLimitError: string | null = $state(null);

	/**
	 * `csvTagsJson` を素直に `csvParseResult?.ok ? ... : null` と書くと、
	 * TypeScript の制御フロー解析が「`$state(null)` で宣言した直後の
	 * 変数は（この時点までの直線的なコード上では再代入が見えないため）
	 * 型が文字通り `null` に絞り込まれる」と判断し、`csvParseResult.rows`
	 * を `never` 上のプロパティアクセスとしてエラーにする（TS の既知の
	 * 挙動 — 実際には `handleCsvFileChange` 等のイベントハンドラ内で
	 * 再代入されるが、それらは別関数のため直線フロー解析には現れない）。
	 * 関数の引数として受け渡すと、引数は呼び出し元の絞り込み履歴を
	 * 引き継がず宣言型（`ImportTagsCsvResult | null`）から素直に絞り込め
	 * るため、これを回避できる。
	 */
	function tagsJsonFromCsvParseResult(result: ImportTagsCsvResult | null): string | null {
		return result?.ok ? JSON.stringify(result.rows.map((r) => r.tag)) : null;
	}

	const csvTagsJson = $derived(tagsJsonFromCsvParseResult(csvParseResult));

	// 連続登録と同じ鮮度追跡 - 検証後にファイルを差し替えたら「登録」を
	// 無効化し、再検証を要求する（新規追加モード）。
	let csvValidatedTagsJson = $state<string | null>(null);
	let csvValidationResult = $state<BatchTagsResult | null>(null);
	let csvValidating = $state(false);
	let csvApplying = $state(false);

	const csvValidatedFresh = $derived(
		csvTagsJson !== null && csvTagsJson === csvValidatedTagsJson && csvValidationResult?.ok === true
	);

	/**
	 * T18-3d 既存更新モードの分類結果。`csvMode === 'update'` かつ構文的に
	 * 妥当な行が1件以上あるときだけ計算する（`tags` が変わるたびに再計算
	 * される - 一括反映/単票編集など他フローでの変更も反映される）。
	 */
	const csvUpdateClassification = $derived.by((): CsvUpdateClassification | null => {
		if (csvMode !== 'update' || !csvParseResult?.ok || csvParseResult.rows.length === 0) {
			return null;
		}
		// アドレスの正規形の解析（下の `$effect`）が済むまでは分類しない（綴りのままの
		// 比較で「変更あり」と見せてから消えることがないように）。
		if (csvCanonicalByLine === null) return null;
		return classifyCsvUpdate(csvParseResult.rows, visibleTags, csvCanonicalByLine);
	});

	/**
	 * R2b-2d: 既存更新モードの CSV の全行のアドレスを `POST /api/tags/parse-addresses` で
	 * 正規形にした結果（行番号 → 正規形かエラー）。`null` = 未取得・取得中。
	 * 同じ接続の行をまとめて 1 回呼び、全行を `tagKind` つきで送る
	 * （`tagCsvDiff.ts::resolveCsvCanonicalAddresses`）。応答は世代番号で守り、
	 * CSV を差し替えた後に届いた古い応答は捨てる。接続は読み込み時に解決した id を使う
	 * （`ParsedCsvTagRow.connectionId`）ので、接続・グループの一覧の付け替えでは再取得しない。
	 */
	let csvCanonicalByLine = $state<CanonicalAddressByLine | null>(null);
	let csvCanonicalSeq = 0;
	$effect(() => {
		const seq = ++csvCanonicalSeq;
		csvCanonicalByLine = null;
		if (csvMode !== 'update' || !csvParseResult?.ok || csvParseResult.rows.length === 0) return;
		const rows = csvParseResult.rows;
		void resolveCsvCanonicalAddresses(rows).then((resolved) => {
			if (seq === csvCanonicalSeq) csvCanonicalByLine = resolved;
		});
	});

	/** プレビュー表の「行番号 → changed 行」引き当て用（エラー表示の index→行番号変換に使う）。 */
	const csvUpdateChangedRows = $derived(
		csvUpdateClassification?.rows.filter((r) => r.category === 'changed') ?? []
	);

	const csvUpdateRowsJson = $derived(
		csvUpdateClassification ? JSON.stringify(csvUpdateClassification.updateRows) : null
	);
	let csvUpdateValidatedRowsJson = $state<string | null>(null);
	let csvUpdateValidationResult = $state<BatchTagsUpdateResult | null>(null);
	let csvUpdateValidating = $state(false);
	let csvUpdateApplying = $state(false);

	const csvUpdateValidatedFresh = $derived(
		csvUpdateRowsJson !== null &&
			csvUpdateRowsJson === csvUpdateValidatedRowsJson &&
			csvUpdateValidationResult?.ok === true
	);

	/** 新規追加/既存更新どちらの検証結果も無効化する（ファイル差し替え・モード切替の共通後始末）。 */
	function invalidateCsvValidation(): void {
		csvValidatedTagsJson = null;
		csvValidationResult = null;
		csvUpdateValidatedRowsJson = null;
		csvUpdateValidationResult = null;
	}

	function resetCsvImport(): void {
		csvParseResult = null;
		csvRawTable = null;
		csvSizeError = null;
		csvRowLimitError = null;
		invalidateCsvValidation();
		if (csvFileInputEl) csvFileInputEl.value = '';
	}

	/** T18-3d モード切替 - ファイルはそのまま保持し、検証結果だけ無効化する（プレビューはモードごとに再計算される）。 */
	function handleCsvModeChange(mode: 'create' | 'update'): void {
		csvMode = mode;
		invalidateCsvValidation();
	}

	/**
	 * T18-3d 受け入れ「上限超過は解析前に理由付き拒否」:
	 * `checkCsvSizeLimit` は `file.text()` の前（＝解析コストをかける前）に
	 * 呼ぶ。行数上限（`checkCsvRowLimit`）はパース後にしか分からないので
	 * `parseTagsCsv` の後に判定する。
	 */
	async function handleCsvFileChange(e: Event): Promise<void> {
		const input = e.target as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;

		csvSizeError = null;
		csvRowLimitError = null;
		csvRawTable = null;
		csvParseResult = null;
		invalidateCsvValidation();

		const sizeCheck = checkCsvSizeLimit(file.size);
		if (!sizeCheck.ok) {
			csvSizeError = sizeCheck.message;
			return;
		}

		const text = await file.text();
		// エラー CSV 再 DL の `original` 列用に、バリデーション前の生セルも
		// 保持しておく（`parseTagsCsv` はバリデーション結果だけを返す）。
		csvRawTable = parseCsv(stripBom(text));

		const result = parseTagsCsv(text, connections, groups);
		if (result.ok) {
			const rowCheck = checkCsvRowLimit(result.rows.length);
			if (!rowCheck.ok) {
				csvRowLimitError = rowCheck.message;
				return;
			}
		}
		csvParseResult = result;
	}

	/**
	 * T18-3d エラー行 CSV 再 DL。parse エラー（構文/必須項目/型不正）と
	 * 既存更新モードの分類エラー（CSV 内重複キー）のどちらか一方だけが
	 * 同時に存在しうる（分類は構文的に妥当な行にしか行わないため）。
	 */
	function handleDownloadCsvErrorRows(): void {
		let rows: { lineNumber: number; message: string; original?: string[] }[] = [];
		if (csvParseResult && !csvParseResult.ok) {
			rows = csvParseResult.errors.map((e) => ({
				lineNumber: e.lineNumber,
				message: e.message,
				original: csvRawTable?.[e.lineNumber - 1]
			}));
		} else if (csvUpdateClassification) {
			rows = csvUpdateClassification.rows
				.filter((r) => r.category === 'error')
				.map((r) => ({
					lineNumber: r.lineNumber,
					message: r.message ?? '',
					original: csvRawTable?.[r.lineNumber - 1]
				}));
		}
		if (rows.length === 0) return;
		downloadCsvText(buildErrorRowsCsv(rows), 'banto-hub-tags-errors.csv');
	}

	async function handleValidateCsv(): Promise<void> {
		if (!csvParseResult?.ok || csvParseResult.rows.length === 0) return;
		csvValidating = true;
		try {
			const checkedJson = csvTagsJson;
			const result = await createTagsBatch(
				csvParseResult.rows.map((r) => r.tag),
				true
			);
			if (result.ok) newlyWritableOf(result);
			csvValidationResult = result;
			csvValidatedTagsJson = checkedJson;
			if (result.ok) {
				toastStore.push('success', `検証OK: ${result.count}件登録できます`);
			} else {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateCsvValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			csvValidating = false;
		}
	}

	async function handleApplyCsv(): Promise<void> {
		if (!csvParseResult?.ok || !csvValidatedFresh) return;
		csvApplying = true;
		try {
			const result = await createTagsBatch(
				csvParseResult.rows.map((r) => r.tag),
				false,
				newlyWritableOf(csvValidationResult).confirmation
			);
			csvValidationResult = result;
			if (result.ok) {
				toastStore.push('success', `${result.count}件登録しました`);
				// T18-4c: 取り込み行が単一グループに収まっていれば group 絞り、
				// 複数グループに跨る場合は絞り無し（`soleGroupId` が null を
				// 返す）でタグ一覧の確認リンクへ。`resetCsvImport()` で `csvParseResult`
				// が消える前に読む必要がある。
				confirmCtaHref = tagsFocusHref({
					groupId: soleGroupId(csvParseResult.rows.map((r) => r.tag.collectionGroupId))
				});
				resetCsvImport();
				await reload();
			} else {
				toastStore.push('error', '一部の行でエラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			await handleTagSaveError(err, invalidateCsvValidation);
		} finally {
			csvApplying = false;
		}
	}

	/**
	 * T18-3d 既存更新モードの「検証」。`updateTagsBatch` を `dryRun: true`
	 * で `changed` 行のみ呼ぶ（`updateRows` が既に changed だけを含む）。
	 */
	async function handleValidateCsvUpdate(): Promise<void> {
		if (!csvUpdateClassification || csvUpdateClassification.updateRows.length === 0) return;
		csvUpdateValidating = true;
		try {
			const checkedJson = csvUpdateRowsJson;
			const result = await updateTagsBatch(csvUpdateClassification.updateRows, true);
			if (result.ok) newlyWritableOf(result);
			csvUpdateValidationResult = result;
			csvUpdateValidatedRowsJson = checkedJson;
			if (result.ok) {
				toastStore.push('success', `検証OK: ${result.count}件更新できます`);
			} else {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateCsvValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			csvUpdateValidating = false;
		}
	}

	/**
	 * T18-3d 既存更新モードの適用。CSV に無い既存タグには一切触れない
	 * （`updateRows` が changed のみのため暗黙削除・暗黙新規作成は発生しない
	 * - `tagCsvDiff.ts` の doc comment 参照）。
	 */
	async function handleApplyCsvUpdate(): Promise<void> {
		if (!csvUpdateClassification || !csvUpdateValidatedFresh) return;
		csvUpdateApplying = true;
		try {
			const result = await updateTagsBatch(
				csvUpdateClassification.updateRows,
				false,
				newlyWritableOf(csvUpdateValidationResult).confirmation
			);
			csvUpdateValidationResult = result;
			if (result.ok) {
				toastStore.push('success', `${result.count}件更新しました`);
				// T18-4c: 新規CSVと同じ考え方 - 更新行が単一グループに収まって
				// いれば group 絞り、複数グループ跨ぎなら絞り無し。
				// `resetCsvImport()` の前に `csvUpdateClassification` を読む。
				confirmCtaHref = tagsFocusHref({
					groupId: soleGroupId(csvUpdateClassification.updateRows.map((r) => r.collectionGroupId))
				});
				resetCsvImport();
				await reload();
			} else {
				toastStore.push(
					'error',
					'一部の行で更新エラーが発生しました。下の一覧を確認してください。'
				);
			}
		} catch (err) {
			// T18-3b の一括反映と同じく、稼働中の 202 キュー投入
			// (QueuedWhileRunningError) も含めて汎用エラートーストに委ねる。
			await handleTagSaveError(err, invalidateCsvValidation);
		} finally {
			csvUpdateApplying = false;
		}
	}

	/** T18-3d 差分プレビュー表の区分ラベル。 */
	function csvUpdateCategoryLabel(category: CsvRowCategory): string {
		switch (category) {
			case 'added':
				return '追加';
			case 'changed':
				return '変更';
			case 'unchanged':
				return '変更なし';
			case 'error':
				return 'エラー';
		}
	}

	/**
	 * T18-3d 差分プレビュー表の「内容」列（changed 行）。`FIELD_LABELS` で
	 * 日本語化し、無ければ raw キーのまま表示する。
	 */
	function formatCsvUpdateDiffs(diffs: CsvUpdateRow['diffs']): string {
		if (!diffs || diffs.length === 0) return '';
		return diffs.map((d) => `${FIELD_LABELS[d.field] ?? d.field}: ${d.from} → ${d.to}`).join(', ');
	}

	// --- T18-3b: 一括操作 (docs/hub/banto-hub-t18-design.md「T18-3b 一括操作」) --
	//
	// 連続登録・CSVインポートの「プレビュー→確認→適用」の流儀を踏襲するが、
	// ここでは対象件数・差分の計算はサーバー往復なしのクライアント純関数
	// （`#lib/banto/tagBulkOps.ts::summarizeBulkChange`）で行う - 選択済み
	// タグの現在値は既にこのページの `tags` にあるため、dry-run を別途
	// 叩かなくても「対象N件・差分」を確認パネルに出せる（実装指示「過剰
	// 実装は避け、最低限『件数＋主要差分を見せてから適用』を満たす」）。

	/**
	 * 一括操作バーのボタンに対応する。`null` は確認パネルを閉じている状態。
	 * `'delete'`（T19 S2-c1、UX-37）は他の3つと違い `updateTagsBatch` では
	 * なく `deleteTagsBatch` を叩く - `bulkRows`/`bulkSummary` の「差分」
	 * 概念を持たず、対象は選択タグの `id` そのもの（`bulkDeleteIds` 参照）。
	 * `'offset-copy'`（T20 ②b、docs/hub/banto-hub-t20-design.md §3.2）はさらに
	 * 別種 - 既存タグの「更新」ではなく `createTagsBatch` による「新規作成」
	 * のため、`bulkRows`/`bulkSummary`/汎用確認パネル（`tag-bulk-confirm-panel`）
	 * には乗せず、構造体登録②aと同じ「プレビュー→検証(dry-run)→登録」の
	 * 専用パネル（`tag-bulk-offset-copy-panel`、下記）を別途持つ。
	 */
	type BulkAction = 'enable' | 'disable' | 'move' | 'delete' | 'offset-copy' | null;
	let bulkAction: BulkAction = $state(null);
	/** `bulkAction === 'move'` のときの移動先グループ（`<select>` の値、未選択は `''`）。 */
	let bulkTargetGroupId = $state('');
	let bulkApplying = $state(false);
	/**
	 * 1 件の追加・編集か一括の変更が、dry run から保存までの途中か。確認（`writableConfirm`）は
	 * 1 つしか出せず、編集ペインを開いたまま一括の操作もできるので、一方の途中は他方の保存を
	 * 始めさせない。`isDrawerBusy` は閉じる・切り替えも止めるので、一括の途中はそこへ含めない。
	 */
	const tagSaving = $derived(creating || saving || bulkApplying);
	/**
	 * 直近の `updateTagsBatch`/`deleteTagsBatch` 応答。`ok: false` のときだけ
	 * 行エラー表示に使う。2つの応答型は `dryRun`/`tags` の有無が違うだけで
	 * `errors` の行エラー形は同一（`bulkRowErrors` スニペット参照）。
	 */
	let bulkResult: BatchTagsUpdateResult | BatchTagsDeleteResult | null = $state(null);

	const selectedTags = $derived(visibleTags.filter((t) => selectedIds.has(t.id)));
	/** T18-3b「選択タグに複数種別混在の場合はグループ移動を無効化」の判定。有効/無効切替は種別混在でも可。 */
	const selectedTagsMixedKind = $derived(hasMixedTagKinds(selectedTags));

	/** 移動先候補 - 選択タグの種別（混在していなければ）に整合するグループのみ（`groupsFor` を再利用）。 */
	const bulkMoveGroupOptions = $derived.by((): CollectionGroup[] => {
		if (selectedTags.length === 0 || selectedTagsMixedKind) return [];
		return groupsFor(selectedTags[0].tagKind);
	});

	const bulkTargetGroupIdNum = $derived.by((): number | null => {
		if (bulkTargetGroupId === '') return null;
		const n = Number(bulkTargetGroupId);
		return Number.isFinite(n) ? n : null;
	});

	/** `updateTagsBatch` に渡す実際の行。移動先未選択など未確定の間は空配列（「適用」を無効化する判定にも使う）。 */
	const bulkRows = $derived.by((): BatchTagUpdateRow[] => {
		if (bulkAction === 'enable') return buildBulkEnableRows(selectedTags, true);
		if (bulkAction === 'disable') return buildBulkEnableRows(selectedTags, false);
		if (bulkAction === 'move' && bulkTargetGroupIdNum !== null) {
			return buildBulkMoveRows(selectedTags, bulkTargetGroupIdNum);
		}
		return [];
	});

	/**
	 * T19 S2-c1: `deleteTagsBatch` に渡す実際の id 一覧。`bulkAction ===
	 * 'delete'` のときだけ非空（「適用」を無効化する判定にも使う - `bulkRows`
	 * と同じ役割を delete 側に持たせたもの）。
	 */
	const bulkDeleteIds = $derived.by((): number[] => {
		if (bulkAction !== 'delete') return [];
		return selectedTags.map((t) => t.id);
	});

	/** 確認パネルの「この内容で一括反映」ボタンを無効化する条件の対象件数。 */
	const bulkTargetCount = $derived(
		bulkAction === 'delete' ? bulkDeleteIds.length : bulkRows.length
	);

	/** 確認パネルの「対象N件・差分」表示。`bulkRows` と同じ確定条件（移動先未選択なら `null`）。 */
	const bulkSummary = $derived.by((): BulkChangeSummary<boolean | number> | null => {
		if (bulkAction === 'enable') return summarizeBulkChange(selectedTags, 'enabled', true);
		if (bulkAction === 'disable') return summarizeBulkChange(selectedTags, 'enabled', false);
		if (bulkAction === 'move' && bulkTargetGroupIdNum !== null) {
			return summarizeBulkChange(selectedTags, 'collectionGroupId', bulkTargetGroupIdNum);
		}
		return null;
	});

	/** 差分テーブルの「変更前/変更後」セル表示 - `enabled` は日本語ラベル、`collectionGroupId` はグループ名に整形する。 */
	function bulkFieldDisplay(action: Exclude<BulkAction, null>, value: boolean | number): string {
		if (action === 'move') return groupName(Number(value));
		return value ? '有効' : '無効';
	}

	function openBulkPanel(action: 'enable' | 'disable' | 'move' | 'delete' | 'offset-copy'): void {
		bulkAction = action;
		bulkTargetGroupId = '';
		bulkResult = null;
		bulkOffsetWords = '';
		invalidateBulkOffsetCopyValidation();
	}

	function closeBulkPanel(): void {
		bulkAction = null;
		bulkTargetGroupId = '';
		bulkResult = null;
		bulkOffsetWords = '';
		invalidateBulkOffsetCopyValidation();
	}

	/**
	 * `deleteTagsBatch` が `ok: false`（一部の行がエラー、例えば演算タグから
	 * 参照されているため削除できない）を返したことを表すマーカー。
	 * `deferredDelete` の `run` は例外だけを失敗として扱う（`onError` を
	 * 呼ぶ契機は throw のみ）ため、`ok: false` をここで例外化して橋渡しする。
	 */
	class BulkDeleteRowErrorResult extends Error {
		result: BatchTagsDeleteResult;
		constructor(result: BatchTagsDeleteResult) {
			super('一部のタグの削除でエラーが発生しました');
			this.result = result;
		}
	}

	/**
	 * 「この内容で一括反映」— 対象件数・差分は既にクライアント側で確認済み
	 * （上のコメント）。有効/無効・移動は dry run し、新しくほかのアプリから書ける
	 * ようになるタグがあるときだけ確認してから適用する。
	 * `errors` が返れば（`ok: false`）確認パネルは開いたまま行エラーを
	 * 表示し、選択・入力はそのまま保持する（連続登録/CSVの「検証」失敗時と
	 * 同じ「直さず再送信できる」形）- **これは enable/disable/move にのみ
	 * 当てはまる**。delete は下のコメント参照。
	 *
	 * T19 S2-c1: `bulkAction === 'delete'` のときだけ `deleteTagsBatch` を
	 * 叩く別経路にする - `updateTagsBatch` 系との違いは「差分プレビューを
	 * 持たない（対象は id そのもの）」「dry run が無い」の2点のみ。
	 * トースト文言は既存の単票削除トースト「削除しました」と部分文字列でも
	 * 被らないよう変えてある（PR #135 の教訓 - 上のコメント参照）。
	 *
	 * T19 S2-c2（UX-40）: delete は即時実行せず `scheduleTagDeletion`
	 * （`deferredDelete`）に委ねる。確認パネルを閉じる・選択解除は即座に
	 * 行う（画面上はもう削除済み）。この結果、`enable`/`disable`/`move` が
	 * 持っている「`ok: false` なら確認パネルを開いたまま行エラーを見せる」
	 * という挙動は delete では維持できない（パネルは既に閉じているため）。
	 * `ok: false` はエラートーストへ倒し、`reload()` で実際の一覧に戻す
	 * （§3.10「取り消し猶予中にタブを閉じる等で実行されなかった場合…」と
	 * 同じ「安全側 = 削除されていない側に倒れる」設計の延長）。
	 */
	async function handleApplyBulk(): Promise<void> {
		if (bulkAction === null) return;
		if (bulkAction === 'delete') {
			if (bulkDeleteIds.length === 0) return;
			const ids = bulkDeleteIds;
			const count = ids.length;
			closeBulkPanel();
			selectedIds = new Set();
			scheduleTagDeletion({
				ids,
				run: async () => {
					const result = await deleteTagsBatch(ids);
					if (!result.ok) throw new BulkDeleteRowErrorResult(result);
				},
				onExecuted: () => {
					toastStore.push('success', `選択した${count}件のタグの削除が完了しました`);
					void reload();
				},
				onError: (err) => {
					const message =
						err instanceof BulkDeleteRowErrorResult
							? '選択タグの一部で削除エラーが発生しました。演算タグから参照されていないか確認してください。'
							: errorMessage(err);
					toastStore.push('error', message);
					void reload();
				}
			});
			return;
		}

		if (bulkRows.length === 0 || tagSaving) return;
		const opener = document.activeElement;
		let canceled = false;
		// 途中で選択や操作が変わっても、dry run した内容を保存する。
		const rows = bulkRows;
		const focusGroupId =
			bulkAction === 'move' && bulkTargetGroupIdNum !== null
				? bulkTargetGroupIdNum
				: soleGroupId(selectedTags.map((t) => t.collectionGroupId));
		bulkApplying = true;
		bulkResult = null;
		try {
			let result = await updateTagsBatch(rows, true);
			if (result.ok) {
				const newlyWritable = newlyWritableOf(result);
				canceled = !(await confirmNewlyWritable(newlyWritable));
				if (canceled) return;
				result = await updateTagsBatch(rows, false, newlyWritable.confirmation);
			}
			bulkResult = result;
			if (result.ok) {
				toastStore.push('success', `選択した${result.count}件を一括反映しました`);
				// T18-4c: move は移動先グループが確定しているのでそれを使う。
				// enable/disable は選択タグ群のグループが単一なら絞り、複数
				// グループへ跨るなら絞り無し（`focusGroupId`）。
				confirmCtaHref = tagsFocusHref({ groupId: focusGroupId });
				closeBulkPanel();
				selectedIds = new Set();
				await reload();
			} else {
				const hint = await pendingHint(
					fieldErrorsFromList(result.errors.flatMap((row) => row.fieldErrors))
				);
				toastStore.push(
					'error',
					'選択タグの一部で更新エラーが発生しました（下の一覧参照）。' + hint
				);
			}
		} catch (err) {
			// T18-3b（収集稼働中の 202 キュー投入）: `QueuedWhileRunningError` も
			// 含め、他の書き込み系呼び出しと同じ汎用エラートーストに委ねる -
			// 現状の単票/連続登録/CSVインポートもこの経路以上の専用UIは
			// 持っていないため、ここだけ特別扱いはしない。
			const hint = await pendingHint(applyFieldErrors(err) ?? {});
			if (hint) toastStore.push('error', errorMessage(err) + hint);
			else await handleTagSaveError(err);
		} finally {
			bulkApplying = false;
			if (canceled) await refocusAfterCancel(opener);
		}
	}

	// --- T20 ②b オフセットコピー (docs/hub/banto-hub-t20-design.md §3.2、
	// 2026-09-05 オーナー決定「命名ルール」) --------------------------------
	//
	// 一括操作バーの追加ボタン。選択済みタグ群を `#lib/banto/offsetCopy.ts`
	// の純関数でオフセット複製し、構造体登録②aと同じ「プレビュー→
	// 検証(dry-run)→登録」の2段階フローで `createTagsBatch` へ渡す。
	// `bulkRows`/`bulkResult`（enable/disable/move/delete が使う
	// `updateTagsBatch`/`deleteTagsBatch` 用の状態）とは独立した専用の状態を持つ
	// - 更新ではなく新規作成のため形が異なる（構造体登録②aの
	// `structForm`/`structValidationResult` 系と同じ役割）。

	/** オフセット（ワード数）の生フォーム入力。TAG-P0-1 と同じ理由で
	 * number input 由来のため `string | number | null`。 */
	let bulkOffsetWords: string | number | null = $state('');

	/** 入力に追従して再計算される割付＋衝突検出結果（下の effect が埋める。`selectedTags` を
	 * source、`tags`（全件）を既存タグ一覧として渡す）。オフセット未入力の間は `null`
	 * （プレビューを出さない - 連続登録/構造体登録と同じ「静かに空のまま」方針）。 */
	let bulkOffsetCopyResult = $state<OffsetCopyResult | null>(null);
	let bulkOffsetCopySeq = 0;
	/** 入力の中身（選択タグとオフセット）が変わったときだけ再計算する（操作の後の `reload()` による一覧の付け替えでは変わらない）。 */
	const bulkOffsetCopyKey = $derived.by((): string | null => {
		if (bulkAction !== 'offset-copy') return null;
		const offset = parseOptionalNumber(bulkOffsetWords);
		if (offset === undefined) return null;
		return JSON.stringify([offset, selectedTags]);
	});

	/** 選択タグのグループの既存タグの内容（別のクライアントの変更で変わる）。 */
	const bulkOffsetCopyExistingKey = $derived(
		bulkAction === 'offset-copy'
			? existingTagsKey(tags, new Set(selectedTags.map((t) => t.collectionGroupId)))
			: null
	);

	/**
	 * R2b-6d-2a: コピー先のアドレスの計算はドライバに任せる（`offsetCopy.ts`。全件を 1 回の
	 * `offset-addresses`（`unit: "words"`）、既存タグの占有は `parse-addresses`）。入力に追従して
	 * 呼ぶので 300ms 待ってから呼び、古い応答は世代番号で捨てる。結果が届くまでプレビューは空
	 * （古い入力のプレビューから登録させない）。
	 */
	$effect(() => {
		const seq = ++bulkOffsetCopySeq;
		const key = bulkOffsetCopyKey;
		void bulkOffsetCopyExistingKey;
		bulkOffsetCopyResult = null;
		if (key === null) return;
		const offset = untrack(() => parseOptionalNumber(bulkOffsetWords));
		if (offset === undefined) return;
		const sources = untrack(() => selectedTags);
		const existingTags = untrack(() => tags);
		const connectionIdForGroup = untrack(() => {
			const snapshotGroups = groups;
			const snapshotConnections = connections;
			return (groupId: number): number | undefined => {
				const group = snapshotGroups.find((g) => g.id === groupId);
				return group
					? snapshotConnections.find((c) => c.id === group.plcConnectionId)?.id
					: undefined;
			};
		});
		const timer = setTimeout(() => {
			void computeOffsetCopy(sources, offset, existingTags, connectionIdForGroup).then((result) => {
				if (seq === bulkOffsetCopySeq) bulkOffsetCopyResult = result;
			});
		}, 300);
		return () => clearTimeout(timer);
	});

	/**
	 * コードレビュー指摘対応（2026-09-05）: 仕様は「正の整数のみ」
	 * （`<input min="1">` は表示上のヒントに過ぎず、JS 実行時の入力を
	 * 弾かない - `offsetCopy.ts::assembleOffsetCopy` が同じ条件で入口
	 * 検証を行い `bulkOffsetCopyResult.errors` を返すが、UI 側でも同じ
	 * 条件を持たせて検証/実行ボタンを無効化し、`title` で理由を示す
	 * - 「無反応のまま」にしない）。
	 */
	const bulkOffsetIsPositiveInteger = $derived.by((): boolean => {
		const offset = parseOptionalNumber(bulkOffsetWords);
		return offset !== undefined && Number.isInteger(offset) && offset >= 1;
	});

	const BULK_OFFSET_INVALID_REASON = 'オフセットは1以上の整数で指定してください';

	/** `createTagsBatch` に渡せる形。衝突が1件でもあれば `null`（実装指示
	 * 「衝突が1件でもあれば実行を無効化」）。 */
	const bulkOffsetCopyTagInputs = $derived(
		bulkOffsetCopyResult && bulkOffsetCopyResult.errors.length === 0
			? offsetCopyRowsToTagInputs(bulkOffsetCopyResult.rows)
			: null
	);

	/** 書けないタグのコピーのうち、書けるようになる件数。 */
	const bulkOffsetBecomesWritableCount = $derived.by(() => {
		const sources = Object.fromEntries(selectedTags.map((t) => [t.id, t]));
		return (bulkOffsetCopyResult?.rows ?? []).filter((row) => {
			const source: Tag | undefined = sources[row.sourceId];
			return (
				source !== undefined &&
				becomesWritableByCopy(source, {
					collectionGroupId: String(row.collectionGroupId),
					tagKind: source.tagKind,
					writableArea: row.writableArea
				})
			);
		}).length;
	});

	const bulkOffsetCopyTagsJson = $derived(
		bulkOffsetCopyTagInputs ? JSON.stringify(bulkOffsetCopyTagInputs) : null
	);

	// dry-run 検証の鮮度管理は構造体登録②a（`structValidatedFresh`）と同じ方式。
	let bulkOffsetCopyValidatedTagsJson = $state<string | null>(null);
	let bulkOffsetCopyValidationResult = $state<BatchTagsResult | null>(null);
	let bulkOffsetCopyValidating = $state(false);
	let bulkOffsetCopyApplying = $state(false);

	const bulkOffsetCopyValidatedFresh = $derived(
		bulkOffsetCopyTagsJson !== null && bulkOffsetCopyTagsJson === bulkOffsetCopyValidatedTagsJson
			? bulkOffsetCopyValidationResult?.ok === true
			: false
	);

	function invalidateBulkOffsetCopyValidation(): void {
		bulkOffsetCopyValidatedTagsJson = null;
		bulkOffsetCopyValidationResult = null;
	}

	async function handleValidateBulkOffsetCopy(): Promise<void> {
		if (!bulkOffsetCopyTagInputs) return;
		bulkOffsetCopyValidating = true;
		try {
			const checkedJson = bulkOffsetCopyTagsJson;
			const result = await createTagsBatch(bulkOffsetCopyTagInputs, true);
			if (result.ok) newlyWritableOf(result);
			bulkOffsetCopyValidationResult = result;
			bulkOffsetCopyValidatedTagsJson = checkedJson;
			if (result.ok) {
				toastStore.push('success', `オフセットコピーの検証OK: ${result.count}件登録できます`);
			} else {
				toastStore.push('error', 'エラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			invalidateBulkOffsetCopyValidation();
			toastStore.push('error', errorMessage(err));
		} finally {
			bulkOffsetCopyValidating = false;
		}
	}

	/**
	 * 「この内容でコピー」。成功で選択解除・パネルを閉じる・一覧 reload()・
	 * 件数付き成功トースト（構造体登録②aと同じ実装指示）。文言は既存トースト
	 * と部分文字列が被らないもの（PR #135 の教訓）。
	 */
	async function handleApplyBulkOffsetCopy(): Promise<void> {
		if (!bulkOffsetCopyTagInputs || !bulkOffsetCopyValidatedFresh) return;
		bulkOffsetCopyApplying = true;
		try {
			const result = await createTagsBatch(
				bulkOffsetCopyTagInputs,
				false,
				newlyWritableOf(bulkOffsetCopyValidationResult).confirmation
			);
			bulkOffsetCopyValidationResult = result;
			if (result.ok) {
				toastStore.push('success', `オフセットコピーで${result.count}件のタグを複製しました`);
				confirmCtaHref = tagsFocusHref({
					groupId: soleGroupId(selectedTags.map((t) => t.collectionGroupId))
				});
				selectedIds = new Set();
				closeBulkPanel();
				await reload();
			} else {
				toastStore.push('error', '一部の行でエラーがあります。下の一覧を確認してください。');
			}
		} catch (err) {
			await handleTagSaveError(err, invalidateBulkOffsetCopyValidation);
		} finally {
			bulkOffsetCopyApplying = false;
		}
	}

	/**
	 * T18-3e: `gridEditMode`（表編集モード）に応じて列定義を差し替える
	 * `$derived.by` - プレーンな `const` のままだと、`editable`/`editor` を
	 * 常に持たせておいて評価結果だけ `gridEditMode` 次第で切り替える実装に
	 * なりがちだが、それは誤り。BantoGrid の `hasEditableColumns` は
	 * `columns.some(c => Boolean(c.editable))`（**関数さえ入っていれば
	 * true** - 呼び出した結果は見ない）で決まり、これが true になると
	 * 単一クリックの `onRowClick` が発火しなくなりダブルクリックへ切り替わる
	 * （`node_modules/@banto/grid-svelte` の `BantoGrid.svelte`
	 * `hasEditableColumns`/`handleCellClick` 参照）。
	 *
	 * そのため OFF（既定）のときは `editable` キー自体を持たせない8列
	 * （既存どおり）を返し、単一クリック編集・複数選択（T18-3b）を厳密に
	 * 維持する。ON のときだけ `enabled` に `editable`/`editor` を
	 * 足し、`unit`/`decimals` の2列を追加する（実装指示「編集モード時のみ
	 * 列追加」- 既存 e2e はいずれも表編集モードへ入らないため、この2列は
	 * 既存 spec のグリッド構造に一切影響しない）。
	 *
	 * `address`/`dataType`/`collectionGroupId`/`tagKind`/`name`/`expression`
	 * は意図的に対象外（型連動・配置規則・DAG・一意制約・外部名変更の連鎖が
	 * 重く、単票 Drawer に誘導する設計判断、実装指示 T18-3e 参照）。
	 *
	 * 各 editable 列の `editable` は関数形 `() => gridEditMode &&
	 * gridEditAllowed` - 「表編集モードON」かつ「収集停止中またはローカル管理中」
	 * （#341、`gridEditAllowed` の doc comment 参照）の両方を満たす間だけ
	 * 実際に編集できる。
	 */
	/** #1255: 1 行の値・品質の表示（タグモニタと同じ `monitorCellDisplay` を通す）。 */
	function qualityCell(row: Tag) {
		return tagValueCell(
			valueStream.values,
			externalNameForTag(row),
			row.unit,
			valueStream.mode,
			stopReasonOf(row)
		);
	}

	function valueCellText(row: Tag): string {
		return qualityCell(row).value;
	}

	const columns = $derived.by((): GridColumn<Tag>[] => {
		const cellEditable = () => gridEditMode && gridEditAllowed;
		const base: GridColumn<Tag>[] = [
			{ id: 'id', header: 'ID', accessor: 'id', width: 60, align: 'right' },
			{
				id: 'name',
				header: '名前',
				accessor: 'name',
				width: 140,
				filterable: true,
				filterType: 'text'
			},
			{ id: 'comment', header: 'コメント', accessor: 'comment', width: 220 },
			{
				id: 'collectionGroupId',
				header: '収集グループ',
				accessor: (row) => groupName(row.collectionGroupId),
				width: 140
			},
			{ id: 'address', header: 'アドレス', accessor: 'address', width: 100 },
			{ id: 'dataType', header: '型', accessor: 'dataType', width: 80 },
			{
				id: 'tagKind',
				header: '種別',
				accessor: (row) =>
					displayTagKind(
						row.tagKind,
						connectionForGroupId(String(row.collectionGroupId))?.protocol
					),
				width: 90
			},
			// #1255 段階 ②: 現在値・品質・時刻（読み取り専用。`editable` を持たせない -
			// 上の `hasEditableColumns` の注意）。値は購読のマップから外部名で引く
			// （`valueStream`。セルの描画が追跡するので列の定義は作り直さない）。
			{
				id: 'currentValue',
				header: '現在値',
				accessor: (row) =>
					tagValueSortKey(valueStream.values, externalNameForTag(row), valueStream.mode),
				format: (_v, row) => valueCellText(row),
				render: valueCell,
				width: 130,
				align: 'right'
			},
			{
				id: 'currentQuality',
				header: '品質',
				accessor: (row) => qualityCell(row).qualityLabel,
				format: (_v, row) => qualityCell(row).qualityLabel,
				render: qualityCellView,
				width: 90
			},
			{
				id: 'currentTime',
				header: '時刻',
				accessor: (row) =>
					tagValueTimeSortKey(valueStream.values, externalNameForTag(row), valueStream.mode),
				format: (_v, row) =>
					tagValueTime(valueStream.values, externalNameForTag(row), valueStream.mode),
				width: 160
			},
			{
				id: 'enabled',
				header: '有効',
				accessor: 'enabled',
				width: 70,
				format: (v) => (v ? 'はい' : 'いいえ'),
				...(gridEditMode ? { editable: cellEditable, editor: 'checkbox' as const } : {})
			},
			{
				id: 'writable',
				header: '書き込み可',
				accessor: 'writable',
				width: 250,
				format: (_v, row) => writableCellLabel(row)
			}
		];
		if (!gridEditMode) return base;
		return [
			...base,
			{
				id: 'unit',
				header: '単位',
				accessor: 'unit',
				width: 90,
				editable: cellEditable,
				editor: 'text' as const
			},
			{
				id: 'decimals',
				header: '小数桁数',
				accessor: 'decimals',
				width: 90,
				editable: cellEditable,
				editor: 'number' as const,
				validate: (value: unknown) => {
					const n = Number(value);
					if (!Number.isInteger(n) || n < MIN_DECIMALS || n > MAX_DECIMALS) {
						return `小数桁数は ${MIN_DECIMALS}〜${MAX_DECIMALS} の整数で指定してください`;
					}
					return null;
				}
			}
		];
	});
</script>

{#snippet dataType64BitHint(
	dataType: TagDataType,
	isModbus: boolean,
	showExample = false,
	wide = true
)}
	{@const showRegisters = isModbus && MODBUS_ONLY_DATA_TYPES.includes(dataType)}
	{@const showPrecision = dataType === 'i64' || dataType === 'u64'}
	{#if showRegisters || showPrecision}
		<p class="hint" class:wide id={showExample ? 'tag-data-type-64bit-hint' : undefined}>
			{#if showRegisters}4 レジスタ（64bit）を占有します。{/if}
			{#if showPrecision}
				値は倍精度浮動小数点で保持されるため、2^53（9,007,199,254,740,992）を超える整数は精度が落ちます。
			{/if}
			{#if showRegisters}
				ワード順は PLC 接続の設定（ワード順）に従います{#if showExample}
					- 例えばオムロン KM-D1-ETN
					のような機種は先頭レジスタが最下位ワード（LowHigh）です。機種のマニュアルで確認してください。{:else}。{/if}
			{/if}
		</p>
	{/if}
{/snippet}

{#snippet tagFields(
	form: FormState,
	errors: Record<string, string>,
	detailOpen: DetailOpenState,
	addressPreflight: AddressPreflightState,
	onAddressInput: () => void,
	onNameInput: () => void,
	groupLocked: boolean,
	describeState: DescribeState,
	onDescribeClick: () => void,
	exprCheck: ExpressionCheckFieldHandlers,
	writableArea: boolean | undefined,
	savedTag?: Tag,
	savedDbDataType?: TagDataType,
	writeRoutes?: WriteRoute[]
)}
	<!--
		TAG-P0-2（docs/hub/banto-hub-desktop-plan.md §9.3、2026-08-10 実装メモ）:
		preflight 失敗（field="configuration"）はどの単票フィールドにも
		属さないフォーム全体エラーのため、個別フィールドの並ぶ form-grid
		の外（上）に置く。create/edit 両方の form がこの snippet を
		render するので、ここ1箇所で両方をカバーする。
	-->
	{#if errors.configuration}
		<p class="err" role="alert">{errors.configuration}</p>
	{/if}
	{#if groupLocked && form.collectionGroupId !== ''}
		<!--
			T19 S1-c（UX-33、docs/hub/banto-hub-t19-design.md「タグ登録の起点」）:
			ツリーで選択したグループから開いた新規登録は、そのグループへの
			登録で確定している - プルダウンを見なくても分かるよう、フォーム
			先頭でも対象グループ名を明示する（実装指示「どのグループに登録
			されるのかが画面上で明確であること」）。
		-->
		<p class="note" data-testid="tag-create-group-locked-note">
			「{groupName(Number(form.collectionGroupId))}」へ登録します。
		</p>
	{/if}
	<!--
		T18-2a（docs/hub/banto-hub-t18-design.md「T18-2a 単票フォーム刷新」、
		TAG-UX-B「入力順を『タグ種別 → 接続／グループ → 名前 → アドレス →
		データ型』とする」）: 常時表示の基本設定。既存フィールドの入力順
		だけを並べ替えたもので、各フィールドの挙動（`required`・
		`groupsFor` 絞り込み・ヒント文言）は元のまま変更していない。
	-->
	<div class="form-grid">
		<label class="field">
			タグ種別
			{#if form.tagKind === DB_TAG_KIND}
				<!--
					S3（docs/hub/banto-hub-external-db-design.md §7 row S3、実装指示4
					「tagKind は固定表示（バッジ）にし、select にはしない」）: db
					タグは postgres 配下のグループを選んだ時点で
					`resolveRegistrationTarget`（`tagOnboarding.ts`）が種別を確定
					させる - ユーザーが手で選ぶものではないため、他のタグ種別と
					違い `<select>` ではなく読み取り専用のバッジで表示する
					（`TAG_KIND_OPTIONS` にも `db` を加えない）。
				-->
				<span class="db-tag-kind-badge" id="tag-kind" data-testid="tag-kind-db-badge">
					db（DB Source）
				</span>
			{:else}
				<select
					id="tag-kind"
					bind:value={form.tagKind}
					disabled={groupLocked}
					aria-invalid={errors.tagKind ? 'true' : undefined}
					aria-describedby={describedBy(errors.tagKind && 'tag-kind-err')}
					onchange={() => {
						// タグ種別を切り替えたら、もう選択できないグループ ID は
						// クリアする（`groupsFor` の絞り込みと矛盾する選択を残さない）。
						if (!groupsFor(form.tagKind).some((g) => String(g.id) === form.collectionGroupId)) {
							form.collectionGroupId = '';
						}
					}}
				>
					{#each TAG_KIND_OPTIONS as opt (opt.value)}
						<option value={opt.value}>
							{tagKindOptionLabel(opt, connectionForGroupId(form.collectionGroupId)?.protocol)}
						</option>
					{/each}
				</select>
			{/if}
			{#if errors.tagKind}<span class="err" id="tag-kind-err">{errors.tagKind}</span>{/if}
		</label>
		<label class="field">
			収集グループ<span class="required">*</span>
			<select
				id="tag-group"
				bind:value={form.collectionGroupId}
				required
				disabled={groupLocked}
				aria-invalid={errors.collectionGroupId ? 'true' : undefined}
				aria-describedby={describedBy(
					(form.tagKind !== 'plc' || form.collectionGroupId !== '') && 'tag-group-hint',
					errors.collectionGroupId && 'tag-group-err'
				)}
			>
				<option value="" disabled>選択してください</option>
				{#each groupsFor(form.tagKind) as group (group.id)}
					<option value={String(group.id)}>{group.name}</option>
				{/each}
			</select>
			{#if form.tagKind === 'computed'}
				<span class="hint" id="tag-group-hint">
					{CALC_CONNECTION_NAME} 接続配下のグループのみ選択できます。
				</span>
			{:else if form.tagKind === 'internal'}
				<span class="hint" id="tag-group-hint">
					{MEM_CONNECTION_NAME} 接続配下のグループのみ選択できます。
				</span>
			{:else if form.tagKind === DB_TAG_KIND}
				<!--
					S3: db タグは postgres（DB Source）接続配下のグループのみ
					選択できる（`groupsFor('db')`参照）。
				-->
				<span class="hint" id="tag-group-hint">postgres 接続配下のグループのみ選択できます。</span>
			{:else if form.tagKind === 'plc' && form.collectionGroupId !== ''}
				<!--
					T18-2a（TAG-UX-B 拡張）: plc タグは収集グループから接続が
					一意に決まるため、選択済みグループがどの接続配下か・実機か
					SIM かをここで先出しする（保存前の確認領域とは別に、選択
					直後にも分かるようにする）。
				-->
				<span class="hint" id="tag-group-hint">
					接続: {connectionForGroupId(form.collectionGroupId)?.name}（{confirmEnvironmentLabel(
						form
					)}）
				</span>
			{/if}
			{#if errors.collectionGroupId}<span class="err" id="tag-group-err">
					{errors.collectionGroupId}
				</span>{/if}
		</label>
		<label class="field">
			名前<span class="required">*</span>
			<input
				id="tag-name"
				type="text"
				bind:value={form.name}
				oninput={onNameInput}
				required
				aria-invalid={errors.name ? 'true' : undefined}
				aria-describedby={describedBy(errors.name && 'tag-name-err')}
			/>
			{#if errors.name}<span class="err" id="tag-name-err">{errors.name}</span>{/if}
		</label>
		<label class="field">
			コメント
			<textarea
				id="tag-comment"
				bind:value={form.comment}
				oninput={(event) => {
					const limited = Array.from(event.currentTarget.value)
						.slice(0, MAX_COMMENT_LENGTH)
						.join('');
					event.currentTarget.value = limited;
					form.comment = limited;
				}}
				rows="3"
				aria-invalid={errors.comment ? 'true' : undefined}
				aria-describedby={describedBy(errors.comment && 'tag-comment-err')}></textarea>
			{#if errors.comment}<span class="err" id="tag-comment-err">{errors.comment}</span>{/if}
		</label>
		{#if form.tagKind === 'plc'}
			<!--
				T18-2b（docs/hub/banto-hub-t18-design.md「T18-2b プロトコル別アドレス
				補助」、TAG-UX-6）: 選択中の収集グループが属する接続の
				`protocol`（`slmp`/`modbus-tcp`/未選択）と `dataType` から、
				アドレス例・対応デバイス・占有範囲・bit 指定可否をここで
				切り替える。マッピング自体は依存ゼロの純関数
				`#lib/banto/tagAddressHelp.ts::addressHelpFor` に切り出してあり
				（受け入れ条件「Modbus 選択時に D100 を推奨例にしない」は
				そちら側のユニットテストで固定）、ここは表示だけを担う。
				`preflightFieldErrors`/`preflightMessage` は入力中の
				デバウンス dry-run 検証（`scheduleAddressPreflight`/
				`runAddressPreflight`、同じ preflight 契約
				`createTagsBatch(..., dryRun=true)` を流用）の表示 - 送信時の
				`errors.address`（`tag-address-err`）とは別枠で、送信前の
				参考表示として `tag-address-preflight` に出す。

				他フィールドと違いここだけ `<label class="field">` で
				input を包まず `<div class="field">` + 明示 `<label for>` に
				している - アドレス例・デバイス一覧・bit 指定ヒントの文章量が
				多く、暗黙ラベル（label の子孫テキスト全体が accessible name
				になる）のままだと「収集グループ」「単位」等、他フィールドの
				ラベル文言をヒント文中にたまたま含んだ瞬間 `getByLabel` が
				両方にマッチしてしまう（実 DOM 検証で発覚 - ヒント文に
				「収集グループ」を含めた版で
				`banto-hub-tags-form.spec.ts`/`banto-hub-tags-p0-2-preflight.spec.ts`
				が、「ビット単位」を含めた版で `banto-hub-tags-revision.spec.ts`
				がそれぞれ多重マッチで落ちた）。`<label for>` で名前を
				「アドレス」だけに固定すれば、ヒント文の言葉選びに関わらず
				安全。
			-->
			{@const protocol = connectionForGroupId(form.collectionGroupId)?.protocol}
			{@const addressHelp = addressHelpFor(
				protocol,
				form.dataType,
				driverFor(protocol),
				driversLoaded
			)}
			{@const preflightFieldErrors = addressPreflight.result
				? fieldErrorsFromList(addressPreflight.result.errors[0]?.fieldErrors ?? [])
				: {}}
			{@const preflightMessage = addressPreflight.checking
				? '確認中…'
				: addressPreflight.result?.ok
					? '検証OK'
					: (preflightFieldErrors.address ?? null)}
			<div class="field">
				<label for="tag-address">アドレス<span class="required">*</span></label>
				<input
					id="tag-address"
					type="text"
					bind:value={form.address}
					oninput={onAddressInput}
					required
					placeholder={addressHelp.placeholder}
					aria-invalid={errors.address ? 'true' : undefined}
					aria-describedby={describedBy(
						addressHelp.driverHelp !== '' && 'tag-address-driver-help',
						'tag-address-hint',
						addressHelp.examples.length > 0 && 'tag-address-examples',
						addressHelp.bitHint !== '' && 'tag-address-bit-hint',
						preflightMessage !== null && 'tag-address-preflight',
						errors.address && 'tag-address-err'
					)}
				/>
				{#if addressHelp.driverHelp !== ''}
					<span class="hint driver-help" id="tag-address-driver-help">
						{addressHelp.driverHelp}
					</span>
				{/if}
				<span class="hint" id="tag-address-hint">
					{addressHelp.deviceHint}{#if addressHelp.occupancyHint !== ''}
						{addressHelp.occupancyHint}{/if}
				</span>
				{#if addressHelp.examples.length > 0}
					<span class="hint" id="tag-address-examples">
						例: {addressHelp.examples.map((e) => `${e.address}（${e.description}）`).join('、')}
					</span>
				{/if}
				{#if addressHelp.bitHint !== ''}
					<span class="hint" id="tag-address-bit-hint">{addressHelp.bitHint}</span>
				{/if}
				{#if preflightMessage !== null}
					<span
						class="hint address-preflight"
						class:address-preflight-checking={addressPreflight.checking}
						class:address-preflight-ok={addressPreflight.result?.ok === true}
						class:address-preflight-error={addressPreflight.result?.ok === false}
						id="tag-address-preflight"
						aria-live="polite"
					>
						{preflightMessage}
					</span>
				{/if}
				{#if errors.address}<span class="err" id="tag-address-err">{errors.address}</span>{/if}
			</div>
		{/if}
		{#if form.tagKind === DB_TAG_KIND}
			<!--
				S3（docs/hub/banto-hub-external-db-design.md §7 row S3、実装指示4）:
				db タグの `address` は PLC アドレスではなく**結果列名**
				（グループの `query_sql` が返す列のうちの1つ）。「列を取得」
				ボタンで `describeCollectionGroup`（`POST
				/api/collection-groups/{id}/describe`）を呼び、対応列（v1は
				数値・bool・日時のみ）を候補として提示する - 未対応列（例
				`text`）はクリックできないグレーアウト表示にし、なぜ選べないか
				（pgType と「未対応（v1 は数値・bool・日時のみ）」）をその場に
				出す。手入力も引き続き可能（`isValidDbColumnAddress` による
				クライアント側の事前検証のみ - 実列名との一致は保存時の
				サーバー検証・preflight に委ねる）。
			-->
			{@const trimmedAddress = form.address.trim()}
			{@const addressFormatInvalid =
				trimmedAddress !== '' && !isValidDbColumnAddress(trimmedAddress)}
			{@const preflightFieldErrors = addressPreflight.result
				? fieldErrorsFromList(addressPreflight.result.errors[0]?.fieldErrors ?? [])
				: {}}
			{@const preflightMessage = addressPreflight.checking
				? '確認中…'
				: addressPreflight.result?.ok
					? '検証OK'
					: (preflightFieldErrors.address ?? null)}
			<div class="field">
				<label for="tag-address">結果列名<span class="required">*</span></label>
				<input
					id="tag-address"
					type="text"
					bind:value={form.address}
					oninput={onAddressInput}
					required
					placeholder="temperature"
					aria-invalid={errors.address || addressFormatInvalid ? 'true' : undefined}
					aria-describedby={describedBy(
						'tag-address-db-hint',
						addressFormatInvalid && 'tag-address-db-format-err',
						preflightMessage !== null && 'tag-address-preflight',
						errors.address && 'tag-address-err'
					)}
				/>
				<span class="hint" id="tag-address-db-hint">
					グループの SQL
					が返す列名をそのまま入力してください（大文字小文字はそのまま区別されます）。
				</span>
				{#if addressFormatInvalid}
					<span class="err" id="tag-address-db-format-err">
						結果列名は英字またはアンダースコアで始まる英数字/アンダースコア（{MAX_DB_COLUMN_NAME_LEN}文字以内）で指定してください。
					</span>
				{/if}
				{#if preflightMessage !== null}
					<span
						class="hint address-preflight"
						class:address-preflight-checking={addressPreflight.checking}
						class:address-preflight-ok={addressPreflight.result?.ok === true}
						class:address-preflight-error={addressPreflight.result?.ok === false}
						id="tag-address-preflight"
						aria-live="polite"
					>
						{preflightMessage}
					</span>
				{/if}
				{#if errors.address}<span class="err" id="tag-address-err">{errors.address}</span>{/if}
				<div class="db-column-candidates">
					<button
						type="button"
						class="secondary"
						disabled={form.collectionGroupId === '' || describeState.loading}
						onclick={onDescribeClick}
					>
						列を取得
					</button>
					{#if describeState.loading}
						<span class="hint">取得中…</span>
					{:else if describeState.error !== null}
						<span class="err">{describeState.error}</span>
					{:else if describeState.columns !== null}
						{#if describeState.columns.length === 0}
							<span class="hint">列がありません（SQL の結果が0列です）。</span>
						{:else}
							<ul class="db-column-list" aria-label="結果列名の候補">
								{#each describeState.columns as col (col.name)}
									<li>
										{#if col.supported}
											<button
												type="button"
												class="db-column-candidate"
												aria-pressed={trimmedAddress === col.name}
												data-testid={`db-column-candidate-${col.name}`}
												onclick={() => {
													form.address = col.name;
													onAddressInput();
												}}
											>
												{col.name}（{col.pgType}）
											</button>
										{:else}
											<span
												class="db-column-candidate db-column-candidate-unsupported"
												data-testid={`db-column-candidate-${col.name}`}
											>
												{col.name}（{col.pgType}） - 未対応（v1 は数値・bool・日時のみ）
											</span>
										{/if}
									</li>
								{/each}
							</ul>
						{/if}
					{/if}
				</div>
			</div>
		{/if}
		{#if form.tagKind === 'computed'}
			{@const errPos =
				exprCheck.preview && !exprCheck.preview.ok && exprCheck.preview.error
					? exprCheck.preview.error.pos
					: null}
			<!--
				#379 レビュー対応4: 式欄は `<label>` で囲む暗黙の関連付けをやめ、
				**`<div class="field wide">` + `for="tag-expression"` の明示形**に
				した。`<label>` の中に「一覧から挿入」ボタン・エラーメッセージ
				ボタン・プレビューまで入っていたため、それらのテキストが textarea の
				アクセシブル名に混ざり、さらにボタンのクリックがラベル活性化
				（textarea へのフォーカス移動）まで引き起こしていた。`.field` は
				flex column のままなので見た目は変わらない。
			-->
			<div class="field wide">
				<label id="tag-expression-label" for="tag-expression">
					式（expression）<span class="required">*</span>
				</label>
				<!--
					#342 段階A: textarea の下にミラー要素（同じフォント・パディング・
					折り返し）を重ね、`pos`（バイト = 文字オフセット、
					`crates/banto-expr/src/error.rs` 冒頭コメント参照）の1文字だけに
					下線を出す。ミラー側の文字色は透明にし、下線を付けた1文字だけ
					`.expr-error-char` で見える背景/下線を出す - textarea 自体の
					背景を透明にして下から透かす（`.expr-field-wrap` 側の doc
					comment参照）。`pos: null`（`SourceTooLong`、または参照タグ・
					循環エラーのように位置を持たないエラー種別）のときは下線を出さず
					メッセージだけにする（実装指示どおり）。
				-->
				<!--
					#380 レビュー対応3: **combobox のロールはこのラッパーに付け、
					`<textarea>` には付けない。** ARIA in HTML が `<textarea>` に
					許す role は「指定しない（暗黙の `textbox`）」だけで、
					`role="combobox"` を直接載せるのは不正。ARIA 1.1 の
					「combobox ラッパー + textbox の子」の形にすれば規格に沿ったまま
					開閉状態を伝えられる。`CommandPalette.svelte` が `role="combobox"`
					を入力要素そのものに付けているのは、あちらが `<input type="text">`
					（role を直接付けてよい要素）だから - 属性の命名と id の作り方は
					そちらに揃えてある。
					`aria-activedescendant`/`aria-autocomplete` は**フォーカスを持つ
					要素**に置く必要があるので textarea 側のまま。ミラーは
					`aria-hidden="true"` なので combobox の中にあっても支障ない。

					#380 レビュー対応C: combobox には**アクセシブル名**が要る。
					`<label>` は入れ子の textarea を指しているだけでラッパーの名前には
					ならないので、`aria-labelledby` でその `<label>` の id を指す
					（`aria-label` を直書きすると表示ラベルと文言がずれるため）。
				-->
				<div
					class="expr-field-wrap"
					role="combobox"
					aria-labelledby="tag-expression-label"
					aria-expanded={exprCheck.completionOpen}
					aria-haspopup="listbox"
					aria-controls={COMPLETION_LISTBOX_ID}
				>
					<div class="expr-mirror" aria-hidden="true">
						{#if errPos !== null}{form.expression.slice(0, errPos)}<span class="expr-error-char">
								{form.expression.slice(errPos, errPos + 1) || ' '}
							</span>{form.expression.slice(errPos + 1)}{:else}{form.expression}{/if}
					</div>
					<textarea
						id="tag-expression"
						bind:value={form.expression}
						bind:this={() => exprTextareaEl, exprCheck.bindTextarea}
						rows="2"
						required
						placeholder="(line1.fast.a + line1.fast.b) / 2"
						aria-invalid={errors.expression ? 'true' : undefined}
						aria-describedby={describedBy(
							'tag-expression-hint',
							errors.expression && 'tag-expression-err'
						)}
						aria-autocomplete="list"
						aria-activedescendant={exprCheck.completionActiveId}
						oninput={exprCheck.onInput}
						oncompositionstart={exprCheck.onCompositionStart}
						oncompositionend={exprCheck.onCompositionEnd}
						onkeydown={exprCheck.onKeydown}
						onclick={exprCheck.onCaretLost}
						onblur={exprCheck.onCaretLost}></textarea>
				</div>
				{#if exprCheck.insertToggleVisible}
					<!--
						#342 段階C: 「一覧から挿入」トグル。ON の間だけ中央グリッドの
						行クリックが「完全名をキャレット位置へ挿入」になる
						（`insertTagRefIntoExpression`）- 編集対象は切り替わらない。
						**フォームが非モーダルのペインに出ているときしか出さない**
						（`insertToggleAvailable`）: 狭幅の `<Modal>`/`<Drawer>` では
						オーバーレイの下のグリッドを触れないため。

						#379 レビュー対応: 表編集モード・複数選択モード中は `disabled`
						（`insertToggleEnabled`） - 前者は BantoGrid が `editable` 列を
						持つ間シングルクリックを `onRowClick` に流さないため押せても挿入
						できず、後者は行クリックの意味が競合する（挿入が優先されて
						1行も選べない）。**どちらのモードも勝手に OFF にはしない**
						（未保存セル編集の破棄確認を迂回しない／選択集合を黙って捨てない）
						ので、理由だけ添える。
					-->
					<div class="expr-insert-row">
						<!--
							#379 レビュー対応: 隣の hint（ON/OFF/使えない理由）を
							`aria-describedby` でボタンへ結びつける。`disabled` のとき
							「なぜ押せないのか」が支援技術に届かないままだったため
							（enabled のときも説明として有用なので常に付けたままにする）。
						-->
						<button
							type="button"
							class="secondary expr-insert-toggle"
							data-testid="tag-expression-insert-toggle"
							aria-pressed={exprCheck.insertArmed}
							aria-describedby="tag-expression-insert-hint"
							disabled={!exprCheck.insertToggleEnabled}
							onclick={exprCheck.onToggleInsert}
						>
							一覧から挿入
						</button>
						<span class="hint" id="tag-expression-insert-hint">
							{#if !exprCheck.insertToggleEnabled}
								表編集モードまたは複数選択モード中は使えません（そのモードを終了してから ON
								にしてください）。
							{:else if exprCheck.insertArmed}
								一覧の行をクリックすると、この欄のキャレット位置に完全名が入ります（Esc で解除）。
							{:else}
								ON にすると、一覧の行クリックでタグの完全名をこの欄へ挿入できます。
							{/if}
						</span>
					</div>
				{/if}
				<span class="hint" id="tag-expression-hint">
					四則・比較・論理・if(c,a,b)・min/max/abs/round/clamp/bit(tag,n)。参照する外部名は他タグ
					（plc/computed/internal）の完全名。保存前に自動でチェックされます。Ctrl+Space または
					Ctrl+.（ドットの入力・2文字以上の入力でも自動）で、接続 → 収集グループ → タグ
					の順に補完できます。
				</span>
				{#if errors.expression}
					<!--
						issue #342 からの意図的な変更（PR 本文にも記載）: issue は
						「入力のたびにキャレットを自動で飛ばす」としていたが、それでは
						打鍵の邪魔になるため自動では飛ばさない - エラーメッセージを
						クリック可能にし、クリックしたときだけキャレットを移動して
						式欄へフォーカスを戻す。
					-->
					<button
						type="button"
						class="err expr-error-jump"
						id="tag-expression-err"
						disabled={errPos === null}
						title={errPos !== null ? 'クリックでエラー位置へ移動' : undefined}
						onclick={() => {
							if (errPos === null) return;
							const el = document.getElementById('tag-expression');
							if (!(el instanceof HTMLTextAreaElement)) return;
							el.focus();
							el.setSelectionRange(errPos, errPos);
						}}
					>
						{errors.expression}
					</button>
				{/if}
				{#if exprCheck.preview && exprCheck.preview.ok}
					<div class="expr-preview" data-testid="expression-preview">
						<p class="note">
							結果型: <strong>{exprCheck.preview.resultType}</strong>
						</p>
						{#if exprCheck.preview.refs.length > 0}
							<p class="note">参照タグ:</p>
							<ul class="expr-refs">
								{#each exprCheck.preview.refs as ref (ref.name)}
									<li>
										<code>{ref.name}</code>（{ref.dataType}{ref.unit
											? `・${ref.unit}`
											: ''}・{ref.tagKind}）
									</li>
								{/each}
							</ul>
						{/if}
						<p class="note">
							試算値:
							{#if exprCheck.preview.preview.evaluated}
								<strong>{exprCheck.preview.preview.value}</strong>
							{:else}
								—{#if exprCheck.preview.preview.reason}
									<span class="hint">（{exprCheck.preview.preview.reason}）</span>
								{/if}
							{/if}
						</p>
					</div>
				{/if}
			</div>
		{/if}
		<!--
			#325（2026-09-08 オーナー決定）: i64/u64/f64 は modbus-tcp 接続配下
			のタグでのみ登録できる。`dataTypeOptionsFor` が選択中グループの
			接続プロトコルからその選択肢自体を絞る（未選択・非 modbus-tcp な
			ら64bit型を出さない） - サーバー側 `banto-tags` の拒否が最終防衛線
			である点は変わらない。`{@const}` は直近の親が `<div class="form-grid">`
			になってしまい使えないため（Svelte の制約 - `{@const}` は
			`{#snippet}`/`{#if}`/`{#each}` 等の直接の子でなければならない）、
			ここは `connectionForGroupId` をその都度呼ぶだけに留める。
		-->
		<label class="field">
			データ型
			<select
				id="tag-data-type"
				bind:value={form.dataType}
				aria-invalid={errors.dataType ? 'true' : undefined}
				aria-describedby={describedBy(errors.dataType && 'tag-data-type-err')}
			>
				<!--
					DB_TAG_ALLOWED_DATA_TYPES は db タグの画面上の型候補を絞る。
					画面では string と i64/u64 を除く。Hub の API は string を拒否し、
					互換性のため i64/u64 の登録・更新を引き続き受け付ける。
					保存済みの i64/u64 は編集フォームに表示し、変更時の選択候補からは外す。
				-->
				{#if form.tagKind === DB_TAG_KIND && (savedDbDataType === 'i64' || savedDbDataType === 'u64')}
					<option value={savedDbDataType} disabled>{savedDbDataType}</option>
				{/if}
				{#each dataTypeOptionsFor(connectionForGroupId(form.collectionGroupId)?.protocol).filter((opt) => form.tagKind !== DB_TAG_KIND || DB_TAG_ALLOWED_DATA_TYPES.includes(opt.value)) as opt (opt.value)}
					<option value={opt.value}>{opt.label}</option>
				{/each}
			</select>
			{#if errors.dataType}<span class="err" id="tag-data-type-err">{errors.dataType}</span>{/if}
		</label>
		{@render dataType64BitHint(
			form.dataType,
			connectionForGroupId(form.collectionGroupId)?.protocol === 'modbus-tcp',
			true
		)}
		{#if form.dataType === 'string'}
			<label class="field">
				文字列長（word数）
				<input
					id="tag-string-length"
					type="number"
					min={MIN_STRING_LENGTH}
					max={MAX_STRING_LENGTH}
					bind:value={form.stringLength}
					aria-invalid={errors.stringLength ? 'true' : undefined}
					aria-describedby={describedBy(
						'tag-string-length-hint',
						errors.stringLength && 'tag-string-length-err'
					)}
				/>
				<span class="hint" id="tag-string-length-hint">
					{MIN_STRING_LENGTH}〜{MAX_STRING_LENGTH} word（1 word = 2バイト）。
				</span>
				{#if errors.stringLength}<span class="err" id="tag-string-length-err">
						{errors.stringLength}
					</span>{/if}
			</label>
			<label class="field">
				文字コード
				<select id="tag-string-encoding" bind:value={form.stringEncoding}>
					<option value="utf8">UTF-8</option>
					<option value="shift_jis">Shift-JIS</option>
				</select>
			</label>
		{/if}
		<label class="field">
			単位
			<input
				id="tag-unit"
				type="text"
				bind:value={form.unit}
				placeholder="℃"
				aria-invalid={errors.unit ? 'true' : undefined}
				aria-describedby={describedBy(errors.unit && 'tag-unit-err')}
			/>
			{#if errors.unit}<span class="err" id="tag-unit-err">{errors.unit}</span>{/if}
		</label>
		<label class="field checkbox">
			<input id="tag-enabled" type="checkbox" bind:checked={form.enabled} />
			有効
		</label>
		{#if form.tagKind === 'internal'}
			<label class="field checkbox">
				<input id="tag-retain" type="checkbox" bind:checked={form.retain} />
				再起動時に最終値を復元（retain）
			</label>
		{/if}
	</div>
	<!--
		T18-2a（TAG-UX-B「常用する基本設定と、詳細設定を fieldset /
		折りたたみで分ける」）: 表示・スケーリングの詳細。`RawLo`/`RawHi`/
		`EngLo`/`EngHi` は「入力下限 (RawLo)」のように日本語ラベルを先出し
		する（TAG-UX-B「『入力下限 (RawLo)』のように日本語を先に表示す
		る」）。`detailOpen.display` が false でも値自体は `form` に残り
		続ける（`<details>` の開閉は表示のみを制御し、束縛先の `form.xxx`
		は変わらない）。
	-->
	<details class="detail-group" bind:open={detailOpen.display}>
		<summary>
			表示・スケーリング
			{#if hasAnyFieldValue(form, DISPLAY_SCALING_VALUE_FIELDS)}
				<!--
					T19 S1-b（UX-36「値が設定されているときは、閉じていてもそれが
					分かるようにする」、2026-09-02 オーナー決定）: RawLo/Hi・
					EngLo/Hi のいずれかに値が入っていれば、詳細を開かなくても
					分かるバッジを summary に出す。閉じたまま気付けないと危険
					（design原文）という安全上の理由。
				-->
				<span class="detail-value-badge" title="値が設定されています">設定あり</span>
			{/if}
		</summary>
		<div class="form-grid">
			<label class="field">
				小数桁数
				<input
					id="tag-decimals"
					type="number"
					min="0"
					bind:value={form.decimals}
					aria-invalid={errors.decimals ? 'true' : undefined}
					aria-describedby={describedBy(errors.decimals && 'tag-decimals-err')}
				/>
				{#if errors.decimals}<span class="err" id="tag-decimals-err">{errors.decimals}</span>{/if}
			</label>
			<label class="field">
				入力下限 (RawLo)
				<input
					id="tag-raw-lo"
					type="number"
					bind:value={form.rawLo}
					aria-invalid={errors.rawLo ? 'true' : undefined}
					aria-describedby={describedBy(errors.rawLo && 'tag-raw-lo-err')}
				/>
				{#if errors.rawLo}<span class="err" id="tag-raw-lo-err">{errors.rawLo}</span>{/if}
			</label>
			<label class="field">
				入力上限 (RawHi)
				<input
					id="tag-raw-hi"
					type="number"
					bind:value={form.rawHi}
					aria-invalid={errors.rawHi ? 'true' : undefined}
					aria-describedby={describedBy(errors.rawHi && 'tag-raw-hi-err')}
				/>
				{#if errors.rawHi}<span class="err" id="tag-raw-hi-err">{errors.rawHi}</span>{/if}
			</label>
			<label class="field">
				換算下限 (EngLo)
				<input
					id="tag-eng-lo"
					type="number"
					bind:value={form.engLo}
					aria-invalid={errors.engLo ? 'true' : undefined}
					aria-describedby={describedBy(errors.engLo && 'tag-eng-lo-err')}
				/>
				{#if errors.engLo}<span class="err" id="tag-eng-lo-err">{errors.engLo}</span>{/if}
			</label>
			<label class="field">
				換算上限 (EngHi)
				<input
					id="tag-eng-hi"
					type="number"
					bind:value={form.engHi}
					aria-invalid={errors.engHi ? 'true' : undefined}
					aria-describedby={describedBy(errors.engHi && 'tag-eng-hi-err')}
				/>
				{#if errors.engHi}<span class="err" id="tag-eng-hi-err">{errors.engHi}</span>{/if}
			</label>
		</div>
	</details>
	{#if form.tagKind !== 'computed' && form.tagKind !== DB_TAG_KIND}
		<!-- 計算・db のタグは書けないので、この欄自体を出さない。 -->
		{@const neverWritable = isNeverWritable(
			writeKindTraits(
				writeTraits(form.tagKind, form.collectionGroupId, writableArea),
				savedTag !== undefined
			)
		)}
		<details class="detail-group" bind:open={detailOpen.write}>
			<summary>書き込み安全設定</summary>
			<div class="form-grid">
				<label class="field wide">
					書込みの種類
					<select
						id="tag-write-kind"
						value={effectiveWriteKind(neverWritable, form.writeKind)}
						disabled={neverWritable}
						aria-invalid={errors.writeKind ? 'true' : undefined}
						aria-describedby={describedBy(
							'tag-write-kind-hint',
							errors.writeKind && 'tag-write-kind-err'
						)}
						onchange={(e) => {
							form.writeKind = (e.currentTarget as HTMLSelectElement).value as TagWriteKind;
						}}
					>
						{#each Object.entries(WRITE_KIND_LABELS) as [value, label] (value)}
							<option {value}>{label}</option>
						{/each}
					</select>
					<span class="hint" id="tag-write-kind-hint">
						{HEARTBEAT_HELP}書込み可のタグだけ選べます。
						{#if writeKindWillReset(neverWritable, form.writeKind)}
							書き込めないタグなので、保存すると「通常」になります。
						{/if}
					</span>
					{#if errors.writeKind}<span class="err" id="tag-write-kind-err">
							{errors.writeKind}
						</span>{/if}
				</label>
			</div>
		</details>
	{/if}
	<!--
		T18-2a（TAG-UX-B「保存前に最終外部名 `{connection}.{group}.{tag}`、
		実機／SIM、書き込み許可を固定領域で確認できるようにする」）:
		`confirmExternalName`/`confirmEnvironmentLabel`/`confirmWriteLabel`
		は現在の `form`（`$state`）を読むだけなので、別途 `$derived` を
		用意しなくてもスニペット本体が再実行されるたびに最新値になる。
	-->
	<div class="confirm-panel">
		<h4 class="confirm-title">保存前の確認</h4>
		<dl class="confirm-list">
			<div class="confirm-row">
				<dt>外部名</dt>
				<dd>{confirmExternalName(form)}</dd>
			</div>
			<div class="confirm-row">
				<dt>実機 / SIM</dt>
				<dd>{confirmEnvironmentLabel(form)}</dd>
			</div>
			<div class="confirm-row">
				<dt>書き込み許可</dt>
				<dd>{confirmWriteLabel(form, savedTag, writableArea)}</dd>
			</div>
			{#if writeRoutes}
				<div class="confirm-row" data-testid="tag-write-routes">
					<dt>書き込みの経路</dt>
					<dd>{routeNames(writeRoutes) || 'なし（今はどのアプリからも書けません）'}</dd>
				</div>
			{/if}
		</dl>
	</div>
{/snippet}

{#snippet continuousCommonFields()}
	<!--
		#325（2026-09-08 オーナー決定）: 64bit 型は modbus-tcp 接続配下の
		タグでのみ登録できる - `dataTypeOptionsFor` 参照（`tagFields` の
		単票フォームと同じ方針）。
	-->
	{@const continuousProtocol = connectionForGroupId(continuousForm.collectionGroupId)?.protocol}
	<label class="field">
		データ型
		<select bind:value={continuousForm.dataType}>
			{#each dataTypeOptionsFor(continuousProtocol) as opt (opt.value)}
				<option value={opt.value}>{opt.label}</option>
			{/each}
		</select>
	</label>
	{@render dataType64BitHint(continuousForm.dataType, continuousProtocol === 'modbus-tcp')}
	{#if continuousForm.dataType === 'string'}
		<label class="field">
			文字列長（word数）
			<input
				type="number"
				min={MIN_STRING_LENGTH}
				max={MAX_STRING_LENGTH}
				bind:value={continuousForm.stringLength}
			/>
			<span class="hint">{MIN_STRING_LENGTH}〜{MAX_STRING_LENGTH} word。連番の増分もこの値。</span>
		</label>
		<label class="field">
			文字コード
			<select bind:value={continuousForm.stringEncoding}>
				<option value="utf8">UTF-8</option>
				<option value="shift_jis">Shift-JIS</option>
			</select>
		</label>
	{/if}
	<label class="field">
		単位
		<input type="text" bind:value={continuousForm.unit} placeholder="℃" />
	</label>
	<label class="field">
		小数桁数
		<input type="number" min="0" bind:value={continuousForm.decimals} />
	</label>
	<label class="field checkbox">
		<input type="checkbox" bind:checked={continuousForm.enabled} />
		有効
	</label>
	<!--
		T19 S1-b（UX-36、単票フォームの `<details class="detail-group">` と
		同じ扱い）: RawLo/RawHi/EngLo/EngHi は既定で
		閉じ、値が入っていれば summary にバッジを出す。
	-->
	<div class="continuous-detail-wrap">
		<details class="detail-group" bind:open={continuousDetailOpen.display}>
			<summary>
				表示・スケーリング
				{#if hasAnyFieldValue(continuousForm, DISPLAY_SCALING_VALUE_FIELDS)}
					<span class="detail-value-badge" title="値が設定されています">設定あり</span>
				{/if}
			</summary>
			<div class="form-grid">
				<label class="field">
					RawLo
					<input type="number" bind:value={continuousForm.rawLo} />
				</label>
				<label class="field">
					RawHi
					<input type="number" bind:value={continuousForm.rawHi} />
				</label>
				<label class="field">
					EngLo
					<input type="number" bind:value={continuousForm.engLo} />
				</label>
				<label class="field">
					EngHi
					<input type="number" bind:value={continuousForm.engHi} />
				</label>
			</div>
		</details>
	</div>
{/snippet}

{#snippet batchRowErrors(result: BatchTagsResult)}
	{#if !result.ok}
		<table class="error-table">
			<thead>
				<tr>
					<th>行</th>
					<th>項目</th>
					<th>内容</th>
				</tr>
			</thead>
			<tbody>
				{#each result.errors as rowError (rowError.index)}
					{#each rowError.fieldErrors as fe, i (i)}
						<tr>
							<td>{rowError.index + 1}</td>
							<td>{fe.field}</td>
							<td>{fe.message}</td>
						</tr>
					{/each}
				{/each}
			</tbody>
		</table>
	{/if}
{/snippet}

{#snippet bulkRowErrors(result: {
	ok: boolean;
	errors: { index: number; id: number; fieldErrors: BatchTagFieldError[] }[];
})}
	{#if !result.ok}
		<table class="error-table">
			<thead>
				<tr>
					<th>#</th>
					<th>ID</th>
					<th>項目</th>
					<th>内容</th>
				</tr>
			</thead>
			<tbody>
				{#each result.errors as rowError (rowError.index)}
					{#each rowError.fieldErrors as fe, i (i)}
						<tr>
							<td>{rowError.index + 1}</td>
							<td>{rowError.id}</td>
							<td>{fe.field}</td>
							<td>{fe.message}</td>
						</tr>
					{/each}
				{/each}
			</tbody>
		</table>
	{/if}
{/snippet}

{#snippet csvParseErrors(errors: CsvRowError[])}
	<table class="error-table">
		<thead>
			<tr>
				<th>行</th>
				<th>内容</th>
			</tr>
		</thead>
		<tbody>
			{#each errors as e, i (i)}
				<tr>
					<td>{e.lineNumber}</td>
					<td>{e.message}</td>
				</tr>
			{/each}
		</tbody>
	</table>
{/snippet}

{#snippet csvBatchRowErrors(result: BatchTagsResult, parsedRows: ParsedCsvTagRow[])}
	{#if !result.ok}
		<table class="error-table">
			<thead>
				<tr>
					<th>行</th>
					<th>項目</th>
					<th>内容</th>
				</tr>
			</thead>
			<tbody>
				{#each result.errors as rowError (rowError.index)}
					{#each rowError.fieldErrors as fe, i (i)}
						<tr>
							<!--
								batchRowErrors（連続登録用）とは違い、ここでの `rowError.index`
								は「CSV データ行(ヘッダ除く)の0起点位置」= `createTagsBatch` に
								送った `csvParseResult.rows` 配列の添字。連続登録の「index+1」
								（プレビュー行番号）とは意味が違うので、実際の CSV ファイル行番号
								に変換するには `parsedRows[index].lineNumber` を引く必要がある
								（`#lib/banto/tagCsv.ts::ParsedCsvTagRow.lineNumber` — ヘッダ行=1,
								最初のデータ行=2）。
							-->
							<td>{parsedRows[rowError.index]?.lineNumber ?? `#${rowError.index}`}</td>
							<td>{fe.field}</td>
							<td>{fe.message}</td>
						</tr>
					{/each}
				{/each}
			</tbody>
		</table>
	{/if}
{/snippet}

{#snippet csvUpdateBatchRowErrors(result: BatchTagsUpdateResult, changedRows: CsvUpdateRow[])}
	{#if !result.ok}
		<table class="error-table">
			<thead>
				<tr>
					<th>行</th>
					<th>ID</th>
					<th>項目</th>
					<th>内容</th>
				</tr>
			</thead>
			<tbody>
				{#each result.errors as rowError (rowError.index)}
					{#each rowError.fieldErrors as fe, i (i)}
						<tr>
							<!--
								csvBatchRowErrors（新規追加用）と同じ理由で、ここでの
								`rowError.index` は `updateTagsBatch` に送った
								`csvUpdateClassification.updateRows`（= changed 行のみ）配列の
								添字。実際の CSV ファイル行番号に変換するには
								`changedRows[index].lineNumber` を引く必要がある
								（changedRows は classification.rows を category === 'changed' で
								絞った、updateRows と同じ並び順の配列 - `csvUpdateChangedRows`
								参照）。
							-->
							<td>{changedRows[rowError.index]?.lineNumber ?? `#${rowError.index}`}</td>
							<td>{rowError.id}</td>
							<td>{fe.field}</td>
							<td>{fe.message}</td>
						</tr>
					{/each}
				{/each}
			</tbody>
		</table>
	{/if}
{/snippet}

{#snippet previewLimitNote(totalCount: number)}
	<!--
		T18-5a（docs/hub/banto-hub-t18-design.md「T18-5a 大量タグ性能」第1段）:
		連続登録/CSV新規/CSV更新差分/一括操作差分の4プレビュー表で共通の
		「表示だけ先頭 PREVIEW_DISPLAY_LIMIT 件に絞る」注記。検証・適用・
		件数サマリ・エラー一覧（batchRowErrors 系）はこの注記と無関係に
		全件を対象にしたまま動く。
	-->
	{#if totalCount > PREVIEW_DISPLAY_LIMIT}
		<p class="note">
			ほか {totalCount - PREVIEW_DISPLAY_LIMIT} 件は表示を省略しています（検証・適用は全 {totalCount}
			件を対象に行われます。エラーは下の一覧に全件表示されます）
		</p>
	{/if}
{/snippet}

<!--
	#375（2026-09-15 オーナー決定）: 「編集」「連続登録」のフォーム本体。
	広幅では非モーダルの右ペイン（`.edit-pane`）、狭幅（ビューポートが ≤900px、
	`layoutNarrow`）では従来どおりオーバーレイの `<Drawer>` から
	同じものを呼ぶため snippet に切り出した。**中身は移動しただけで無変更**
	- 保存・検証・エラー表示・式チェックの経路は一切変えていない。
-->
{#snippet editFormBody()}
	<!--
		#1280 PR2（docs/hub/hub-manual-write-design.md §7.1）: 「値を書き込む」欄。表編集モード
		（`gridEditMode`）の間と、タグの定義を直している最中（未保存の変更あり）は出さない
		（定義の編集中の誤操作を避ける、Q7）。選んだタグが変わるたびに読み直す（`{#key}`）。
		送るのは欄の確認のモーダルの「書き込む」だけ。
	-->
	{#if selected && !gridEditMode && !isDrawerDirty()}
		{@const writeCell = qualityCell(selected)}
		{#key selected.id}
			<TagWritePanel
				tagId={selected.id}
				current={{
					value: writeCell.value,
					quality: writeCell.qualityLabel,
					qualityTitle: writeCell.qualityTitle,
					time: tagValueTime(valueStream.values, externalNameForTag(selected), valueStream.mode)
				}}
				showHistoryLink={isAdmin(sessionStore.role)}
			/>
		{/key}
	{/if}
	<form
		class="drawer-section"
		onsubmit={(e) => {
			e.preventDefault();
			void saveEdit();
		}}
	>
		{#if editConflict}
			<!--
					T18-1（TAG-UX-C 4点目「差分表示 UI」、docs/hub/banto-hub-desktop-plan.md
					§9.4）: revision 競合の差分パネル。フォーム上部に置き、
					「あなたの入力（editForm、下のフォームにも反映済み）」と
					「サーバー最新」をフィールド単位で並べる。差分が0件（内容は
					同じだが revision だけ進んだ稀ケース）でもパネル自体は出す。
				-->
			<div class="conflict-panel">
				<h4 class="conflict-title">他のクライアントが先に更新しています</h4>
				{#if editConflict.fields.length === 0}
					<p class="note">内容は同じですが revision が進んでいます。</p>
				{:else}
					<table class="preview-table">
						<thead>
							<tr>
								<th>項目</th>
								<th>あなたの入力</th>
								<th>サーバー最新</th>
							</tr>
						</thead>
						<tbody>
							{#each editConflict.fields as f (f.key)}
								<tr>
									<td>{f.label}</td>
									<td>{f.local}</td>
									<td>{f.server}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				{/if}
				<div class="actions" use:keepToastsClear>
					<button
						type="button"
						class="secondary"
						onclick={resolveConflictWithServer}
						disabled={isDrawerBusy()}
					>
						サーバー最新を採用
					</button>
					<button
						type="button"
						onclick={() => void resolveConflictWithLocal()}
						disabled={isDrawerBusy() || tagSaving}
					>
						自分の内容で再保存
					</button>
				</div>
			</div>
		{/if}
		{@render tagFields(
			editForm,
			editErrors,
			editDetailOpen,
			editAddressPreflight,
			() => scheduleAddressPreflight(editForm, 'edit'),
			// 2026-09-01: 名前空欄→アドレス自動プリフィルは対象外（既存タグの
			// 名前を空にするのは「消したい」意図かもしれないため - 実装指示
			// どおり編集フォームは対象外にする）。何もしない no-op を渡す。
			() => {},
			// T19 S1-c（UX-33）: 編集フォームはグループ確定の対象外
			// （`createGroupLocked` 宣言のコメント参照 - ロックは create
			// Drawer 限定）。
			false,
			editDescribeState,
			() => void runDescribeGroup(editForm.collectionGroupId, 'edit'),
			editExprFieldHandlers(),
			// 編集では確認の表示だけが使う（書込みの種類は `writeKindTraits` が変えない）。
			formWritableArea,
			selected ?? undefined,
			editSourceTag?.tagKind === DB_TAG_KIND ? editSourceTag.dataType : undefined
		)}
		<div class="actions" use:keepToastsClear>
			<button type="submit" disabled={isDrawerBusy() || tagSaving}>保存</button>
			<!--
					T18-3a（docs/hub/banto-hub-t18-design.md「T18-3a タグ複製」）: 起動口。
					文言は既存トースト「作成しました」/「更新しました」/「削除しました」や
					ボタン名「タグを追加」「保存して次を追加」「保存して閉じる」「保存」
					「削除」と部分文字列としても被らないものにする（`tagTreeContextMenu.ts`
					冒頭コメントの教訓、PR #135 CI 回帰と同じ配慮）。
				-->
			<button
				type="button"
				class="secondary"
				data-testid="tag-duplicate-button"
				onclick={() => selected && openDuplicateDrawer(selected)}
				disabled={isDrawerBusy()}
			>
				このタグを複製
			</button>
			<button type="button" class="danger" onclick={handleDelete} disabled={isDrawerBusy()}>
				削除
			</button>
		</div>
	</form>
{/snippet}

{#snippet continuousFormBody()}
	<!--
		R2b-6d-3（実機の確かめ 2026-10-24）: アドレスの説明・placeholder は単体の欄と同じく
		`addressHelpFor`（ドライバの `addressHelp` をそのまま出す。UI にプロトコルの知識を持たない）。
		以前は MELSEC 固有の説明（X/Y/B/W/SB/SW/DX/DY の 16 進）と `D3000` が固定で出ていた。
	-->
	{@const addrProtocol = connectionForGroupId(continuousForm.collectionGroupId)?.protocol}
	{@const addrHelp = addressHelpFor(
		addrProtocol,
		continuousForm.dataType,
		driverFor(addrProtocol),
		driversLoaded
	)}
	<div class="drawer-section">
		<p class="note">
			名前パターン（<code>{'{n}'}</code>が連番に置き換わります。例:
			<code>temp{'{n}'}</code> + 開始1 + 3点 → temp1, temp2,
			temp3）・開始アドレス・点数・共通設定から連続タグを一括生成します。アドレスの増分はデータ型から自動決定（i16/u16
			等のワード型は+1、i32/u32/f32 は+2、i64/u64/f64 は+4、string は文字列長分）。<code>
				.N
			</code>（ビット位置）付きのアドレス（ワード内のビット指定。書き方はドライバによる）はワード内
			bit 連番になります（bit15 の次は次ワードの
			bit0）。桁上がりなどアドレスの進み方はドライバのアドレス規則に従います。
		</p>
		{#if continuousForm.collectionGroupId !== ''}
			<!--
					T19 S1-c（UX-33）: 連続登録はツリーでグループが選択されている
					ときだけ提示される（ツールバー側の `registrationTarget` 判定、
					`openContinuousDrawer` 参照）ため、開いた時点で対象グループは
					既に確定している - フォーム先頭でも明示する。
				-->
			<p class="note" data-testid="tag-continuous-group-locked-note">
				「{groupName(Number(continuousForm.collectionGroupId))}」へ連続登録します。
			</p>
		{/if}
		<div class="form-grid">
			<label class="field">
				対象グループ
				<!--
						T19 S1-c（UX-33）: 対象は開いた時点のツリー選択で確定済みの
						ため、変更不能にする（上のノート参照）。
					-->
				<select bind:value={continuousForm.collectionGroupId} disabled>
					<option value="" disabled>選択してください</option>
					{#each groupsFor('plc') as group (group.id)}
						<option value={String(group.id)}>{group.name}</option>
					{/each}
				</select>
			</label>
			<label class="field">
				名前パターン
				<input
					type="text"
					bind:value={continuousForm.namePattern}
					placeholder="tag{'{n}'}"
					oninput={() => {
						// T19 S1-b（UX-35）: ユーザーが直接編集した合図 - 以後は
						// 開始アドレス入力に追従させない（上の
						// `continuousNamePatternTouched` 宣言のコメント参照）。
						continuousNamePatternTouched = true;
					}}
				/>
			</label>
			<label class="field">
				開始番号
				<input
					type="number"
					bind:value={continuousForm.startNumber}
					oninput={() => {
						continuousStartNumberTouched = true;
					}}
				/>
			</label>
			<label class="field">
				開始アドレス
				<input
					type="text"
					bind:value={continuousForm.startAddress}
					placeholder={addrHelp.placeholder}
				/>
				{#if addrHelp.driverHelp !== ''}
					<span class="hint driver-help">{addrHelp.driverHelp}</span>
				{/if}
				{#if addrHelp.deviceHint !== ''}
					<span class="hint">{addrHelp.deviceHint}</span>
				{/if}
				{#if addrHelp.examples.length > 0}
					<span class="hint">
						例: {addrHelp.examples.map((e) => `${e.address}（${e.description}）`).join('、')}
					</span>
				{/if}
			</label>
			<label class="field">
				点数
				<input type="number" min="1" max={MAX_CONTINUOUS_COUNT} bind:value={continuousForm.count} />
			</label>
			{@render continuousCommonFields()}
		</div>

		{#if groups.length === 0}
			<p class="note">
				先に 収集グループ を1件以上登録してください。
				<!-- T19 S1-d（UX-30、2026-09-03）: 上の empty-state と同じ理由で
					     `/collection-groups` への遷移をその場で Drawer を開くボタンへ
					     差し替えた。 -->
				<button type="button" class="onboarding-cta" onclick={() => openGroupCreateDrawer()}>
					収集グループを作成
				</button>
			</p>
		{/if}

		{#if continuousPreview && !continuousPreview.ok}
			<p class="err">{continuousPreview.error}</p>
		{:else if continuousPreview?.ok}
			<h4>プレビュー（{continuousPreview.rows.length}件）</h4>
			<div class="preview-wrap">
				<table class="preview-table">
					<thead>
						<tr>
							<th>#</th>
							<th>名前</th>
							<th>アドレス</th>
						</tr>
					</thead>
					<tbody>
						{#each continuousPreview.rows.slice(0, PREVIEW_DISPLAY_LIMIT) as row, i (i)}
							<tr>
								<td>{i + 1}</td>
								<td>{row.name}</td>
								<td>{row.address}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{@render previewLimitNote(continuousPreview.rows.length)}

			{#if validationResult}
				{@render batchRowErrors(validationResult)}
			{/if}

			{#if continuousValidatedFresh}
				<NewlyWritableNotice newlyWritable={validationResult?.newlyWritable} />
			{/if}
			<div class="actions" use:keepToastsClear>
				<button type="button" onclick={handleValidateContinuous} disabled={isDrawerBusy()}>
					検証
				</button>
				<button
					type="button"
					onclick={handleApplyContinuous}
					disabled={!continuousValidatedFresh || isDrawerBusy()}
				>
					登録
				</button>
				{#if !continuousValidatedFresh}
					<span class="hint">
						先に「検証」を実行してください（フォームを変更すると再検証が必要）。
					</span>
				{/if}
			</div>
		{/if}
	</div>
{/snippet}

<div class="page">
	<div class="page-header">
		<h2>タグ登録</h2>
	</div>

	<div class="content" bind:this={contentEl}>
		<!--
			#375: 非モーダルの編集ペイン。**オーバーレイを持たず、
			`role="dialog"`/`aria-modal` も付けない** - 編集中も左ツリーと
			中央グリッドをそのまま操作できることが目的なので、モーダルの
			マークアップにしてはいけない。開いた瞬間にフォーカスを奪う
			こと（Drawer の `focusFirst` 相当）もしない。閉じるのは
			ヘッダーの「閉じる」ボタンと保存成功後だけ（Esc では閉じない
			- `Drawer.svelte` のような window keydown ハンドラを持たない）。

			#1253: `ThreePaneDock` の右（属性）。snippet は幅によらず常に渡し（出したり
			消したりすると部品の構造の変更になる）、編集のフォームは広い表示で編集中の
			ときだけ描く（`editPaneOpen`）。ランドマーク（`complementary`）と名前
			（`drawerTitle`）はこの `<aside>` が持つ（部品のパネルの名前は「属性」）。
			据え置き（`persistent`）なので、広い表示の中で隠す・浮かせる・ドッキングし直す・
			既定に戻すをしても pane の DOM を作り直さない（フォームの DOM・IME・キャレット・
			スクロールが残る）。広い ⇄ 狭いの切り替えでは、この `{#if editPaneOpen}` の
			フォームと Drawer／Modal の中のフォームが入れ替わるので DOM は残らず、残るのは
			ページの状態にあるバインドした値だけ（冒頭の doc）。部品の ✕ は隠すだけ
			（フォームは閉じない。閉じるのはヘッダーの「閉じる」= 未保存の確認つき）。
		-->
		{#snippet editPane()}
			{#if editPaneOpen}
				<aside class="edit-pane" aria-label={drawerTitle}>
					<div class="edit-pane-header">
						<h3>{drawerTitle}</h3>
						<button
							type="button"
							class="edit-pane-close"
							onclick={requestCloseEditPane}
							aria-label="閉じる"
						>
							×
						</button>
					</div>
					<div class="edit-pane-body">
						{#if drawerMode === 'edit' && selected && canWrite}
							{@render editFormBody()}
						{:else if drawerMode === 'create' && canWrite}
							<!-- #342 段階C: 新規作成も広幅では同じペインへ（下の `<Modal>` は狭幅専用）。 -->
							{@render createFormBody()}
						{:else if drawerMode === 'continuous' && canWrite}
							{@render continuousFormBody()}
						{/if}
					</div>
				</aside>
			{:else}
				<div class="attribute-empty" data-testid="tag-attribute-empty">
					{#if !canWrite}
						<p class="note" data-testid="tag-write-viewer-reason">
							属性の編集と値の書き込みには、編集者以上の権限が要ります。
						</p>
					{:else if layoutNarrow && paneCapableMode}
						<p class="note">狭い画面では、編集は画面の手前のダイアログに出ます。</p>
					{:else if canWrite}
						<p class="note">
							一覧のタグを選ぶと、ここに属性を出して編集できます。グループを選ぶと「タグを追加」も使えます。
						</p>
					{/if}
				</div>
			{/if}
		{/snippet}
		<!--
			#378（2026-09-16 オーナー決定）: 狭幅では左ツリーを退避する。#1253 から退避は
			部品の狭い表示（左端の自動で隠す帯。タブで引き出し、Esc・外の押下・選択で戻り、
			フォーカスはタブへ戻る）。狭幅の判定は従来どおりビューポート
			（`mobileNavStore.isNarrow`、`narrowOverride`。2026-11-18 オーナー決定、#1182）で、
			`layoutNarrow` へ書き出す。ツリーは引き出すたびに作り直さない（`keepMounted`。
			展開の状態を保つ）。右（属性）は据え置き（`persistent`。保つのは広い表示の中の
			pane の DOM で、広い ⇄ 狭いをまたいで残るのはバインドした値だけ。上の `editPane` のコメント）。
			中央のツールバーには、閉じていても何で絞り込まれているかが分かるよう、現在の
			ツリー選択名を出す。
		-->
		<ThreePaneDock
			bind:this={threePane}
			{dock}
			initialLayout={dockLayoutTarget.initialLayout}
			onRestore={(status) => (dockRestoreStatus = status)}
			onLayoutCommit={reportLayout}
			onPopOut={popOut.onPopOut}
			capabilities={dockCapabilities}
			bind:leftOpen={treeShown}
			bind:rightOpen={rightShown}
			bind:narrow={layoutNarrow}
			narrowOverride={mobileNavStore.isNarrow}
			rightWidth={EDIT_PANE_DEFAULT_WIDTH}
			keepMounted={(id) => id === 'left'}
			persistent={(id) => id === 'right'}
			panels={dockPanels}
			messages={dockMessages}
			right={editPane}
		>
			{#snippet left()}
				<div class="tree-pane" data-testid="tag-tree-pane" bind:this={treePaneEl}>
					<!--
						T19 S1-a（docs/hub/banto-hub-t19-design.md §7.1「常時表示の
						『新規作成』入口」）: 接続・グループの作成は右クリック
						（と Shift+F10）だけが入口だったため、旧 `plc-connections`/
						`collection-groups` 画面が持っていた常設ボタンに相当する
						入口をツリー上部に置く。タグ用ツールバー（右ペインの
						「新規登録」「連続登録」「CSVインポート」）とは対象が違う
						ため混ぜない - 別のツールバーとしてツリー側に置く。
						`canWrite` が無ければ出さない（既存の権限判定は緩めない）。
					-->
					{#if canWrite}
						<div class="tree-toolbar">
							<button type="button" class="secondary" onclick={openConnectionCreateDrawer}>
								PLC接続を追加
							</button>
							<button type="button" class="secondary" onclick={() => openGroupCreateDrawer()}>
								収集グループを追加
							</button>
						</div>
					{/if}
					<ConnectionTree
						{connections}
						{groups}
						tags={visibleTags}
						selectedId={treeSelectedId}
						selectionFollowsFocus={!layoutNarrow}
						onselect={handleTreeSelect}
						oncontextmenu={handleTreeContextMenu}
					/>
				</div>
			{/snippet}
			<div class="right-pane">
				<!--
					#1253: 枠の操作のツールバー（`ThreePaneDock` には開閉の帯が無い）。広い表示では
					ツリーと属性の表示・非表示（「表示」メニューのチェックと同じ状態）、狭い表示では
					左右の端の帯のタブが開く経路（このトグルは出さない）。「表示」メニューは両方で出す。
				-->
				<div class="frame-toolbar">
					{#if !layoutNarrow}
						<button
							type="button"
							class="tool-button"
							aria-pressed={treeShown}
							data-testid="tag-tree-toggle"
							bind:this={treeToolbarToggleEl}
							onclick={() => (treeShown = !treeShown)}
						>
							{TREE_PANE_LABEL}
						</button>
					{/if}
					<span class="tree-selection" data-testid="tag-tree-selection">
						{treeSelectionLabel}
					</span>
					{#if settingsGroup && isReadOnlyGroup(settingsGroup)}
						<span class="read-only-badge" data-testid="tag-group-read-only">読み取り専用</span>
					{/if}
					<!--
						#1255: 値の列の購読の状態（タグモニタと同じ文言。バックプレッシャ切断・
						止まっている間は色を変える）。
					-->
					<span
						class="stream-status"
						class:status-warning={valueStream.status.warning}
						data-testid="tag-stream-status"
						title={valueStream.status.text}
					>
						<span
							class="ws-dot"
							class:on={valueStream.status.kind === 'connected'}
							class:off={valueStream.status.kind !== 'connected'}
						></span>
						<span class="stream-status-text">{valueStream.status.text}</span>
						{#if valueStream.status.resumable}
							<button type="button" class="tool-button" onclick={valueStream.resume}>再接続</button>
						{/if}
					</span>
					{#if externalConfigChanged}
						<span class="stream-status status-warning" data-testid="tag-config-changed">
							<span class="stream-status-text">設定が変わった可能性があります</span>
							<button
								type="button"
								class="tool-button"
								data-testid="tag-config-changed-reload"
								onclick={() => void reloadAfterExternalChange()}
							>
								読み直す
							</button>
						</span>
					{/if}
					<span class="frame-toolbar-spacer"></span>
					<button
						type="button"
						class="tool-button"
						data-testid="tag-watch-add"
						disabled={watchAddTargets.length === 0}
						title={watchAddTargets.length === 0
							? '見張りに足すタグを選んでください（属性に出している行、複数選択なら選んだ行）'
							: '値を見張る窓にタグを足します'}
						onclick={() => addWatchTags(watchAddTargets)}
					>
						見張りに足す
					</button>
					{#if !layoutNarrow}
						<button
							type="button"
							class="tool-button"
							aria-pressed={rightShown && !rightCollapse.collapsed}
							data-testid="tag-attribute-toggle"
							onclick={() => {
								if (rightCollapse.collapsed) rightCollapse.open();
								else rightShown = !rightShown;
							}}
						>
							{ATTRIBUTE_PANE_LABEL}
						</button>
					{/if}
					{#if viewItems.length > 0}
						<Menu label="表示">
							{#snippet trigger(props)}
								<button type="button" class="tool-button" data-testid="tag-view-menu" {...props}>
									表示
								</button>
							{/snippet}
							{#each viewItems as item (item.id)}
								{#if item.kind === 'separator'}
									<MenuSeparator />
								{:else if item.kind === 'checkbox' && !layoutNarrow}
									<MenuItem
										label={item.label}
										kind="checkbox"
										checked={item.checked}
										onSelect={() => selectViewItem(item)}
									/>
								{:else}
									<MenuItem label={item.label} onSelect={() => selectViewItem(item)} />
								{/if}
							{/each}
						</Menu>
					{/if}
				</div>
				<!--
					#1179 PR3a（docs/hub/banto-hub-ui-improvement-proposal.md §HUB への当てはめ、
					2026-11-17 オーナー決定）: 中央はタブで「タグ一覧」と「設定」を切り替える。
					「すべて」には「設定」が無いので、タブ列ごと隠す（`Tabs` の `hideSingleTab`、banto v7.5.0。
					`.view-tabs.single` はそのときのパネルの上の余白を詰めるだけ）。
					「タグ一覧」のパネルは「すべて」と対象の間で作り直さない（`Tabs` は
					タブを id の鍵で描くので、同じ `list` のパネルが残る）。「設定」へ移ると
					グリッドは外れ、戻ると作り直す（絞り込み・選択・表編集の保留はページの状態）。
					`value` は関数バインディング: 未保存の確認でキャンセルされたら、getter が
					元のタブを返す（`setActiveTabFromTabs`）。
				-->
				<div class="view-tabs" class:single={treeFilter.type === 'all'}>
					<Tabs
						tabs={viewTabs}
						hideSingleTab
						bind:value={() => activeTab, setActiveTabFromTabs}
						label="表示の切り替え"
					>
						{#snippet panel(id)}
							{#if id === 'list'}
								<div class="list-pane">
									<div class="toolbar">
										{#if canWrite}
											<!--
												T19 S1-c（UX-33、docs/hub/banto-hub-t19-design.md「タグ登録の
												起点」、2026-09-02 オーナー決定「グループ選択時に右画面を
												出し、そのグループに対して登録する」）: 「新規登録」
												「連続登録」はツリーでグループが選択されているときだけ出す
												- `registrationTarget`（依存ゼロの純関数
												`resolveRegistrationTarget`、`tagOnboarding.ts`）が
												「すべて」ノード・接続ノード選択時は `null` を返す
												（タグは必ずグループに属するため、これらの選択では登録先が
												一意に決まらない - 実装指示のとおりの扱い）。`null` の間は
												ボタンを消すだけでなく案内を出す（実装指示「ただ消えるだけに
												しないこと」）。

												CSVインポートだけは対象外 - CSV は行ごとに `connection`/
												`group` 列で対象グループを指定でき、1ファイルが複数グループに
												またがりうる（`tagCsv.ts::parseCsvRows` 参照）。ツリー選択に
												紐づけると「選択中のグループにしか取り込めない」という誤解や
												制約を生むだけなので、従来どおりツリー選択と無関係に常時表示
												する（2026-09-03 実装判断）。
											-->
											{#if registrationTarget}
												<span class="registration-target" data-testid="tag-registration-target">
													「{registrationTarget.groupName}」へ登録
												</span>
												<button type="button" onclick={openCreateDrawer}>タグを追加</button>
												<button
													type="button"
													onclick={openContinuousDrawer}
													disabled={!registrationTarget.supportsContinuous}
													title={registrationTarget.supportsContinuous
														? undefined
														: '連続登録は PLC アドレスを持つ収集グループでのみ使えます'}
												>
													連続登録
												</button>
												<!--
													T20 ②a（docs/hub/banto-hub-t20-design.md §3.2、2026-09-04）:
													構造体タグ登録の起動導線。連続登録と同じく PLC アドレスの
													算術前提の機能のため、対象グループの制約も同一。
												-->
												<button
													type="button"
													data-testid="struct-reg-open"
													onclick={openStructDrawer}
													disabled={!registrationTarget.supportsContinuous}
													title={registrationTarget.supportsContinuous
														? undefined
														: '構造体登録は PLC アドレスを持つ収集グループでのみ使えます'}
												>
													構造体登録
												</button>
											{:else}
												<span class="registration-hint" data-testid="tag-registration-hint">
													左のツリーで収集グループを選択すると、ここにタグを追加・連続登録の操作が表示されます
												</span>
											{/if}
											<button type="button" onclick={openCsvDrawer}>CSVインポート</button>
											<!-- T18-3b: 選択列を追加する代わりに、行クリックの意味そのものを
												「編集を開く」⇔「選択を切り替える」で切り替えるトグル
												（`selectTag`/`toggleSelectRow` の doc comment 参照）。 -->
											<button
												type="button"
												class="secondary"
												data-testid="tag-selection-mode-toggle"
												onclick={toggleSelectionMode}
											>
												{selectionMode ? '複数選択を終了' : '複数選択'}
											</button>
											<!-- T18-3e: セル編集/TSV貼付の表編集モード。収集停止中、または
												ローカル管理中（#341）のみ ON にできる（`gridEditAllowed` /
												`toggleGridEditMode` の doc comment 参照）。ON中は
												selectionMode と相互排他。 -->
											<button
												type="button"
												class="secondary"
												data-testid="tag-grid-edit-mode-toggle"
												disabled={!gridEditMode && !gridEditAllowed}
												title={!gridEditAllowed
													? 'ロックダウン後は収集停止中のみ表編集できます'
													: undefined}
												onclick={toggleGridEditMode}
											>
												{gridEditMode ? '表編集を終了' : '表編集'}
											</button>
										{/if}
										<!-- T18-3d: 出力範囲（全件/絞り込み結果/選択行）。選択行は
											選択が1件も無ければ選べない（disabled option）。 -->
										<select
											class="csv-export-scope"
											data-testid="tag-csv-export-scope"
											bind:value={csvExportScope}
											title="CSVエクスポートの対象範囲"
										>
											<option value="all">全件（{visibleTags.length}件）</option>
											<option value="filtered">絞り込み結果（{filteredTags.length}件）</option>
											<option value="selected" disabled={selectedIds.size === 0}>
												選択行（{selectedIds.size}件）
											</option>
										</select>
										<button type="button" class="secondary" onclick={handleExportCsv}>
											CSVエクスポート
										</button>
										<input
											type="search"
											class="search-box"
											placeholder="外部名・名前・アドレスで検索"
											bind:value={searchQuery}
										/>
										<span class="count">{filteredTags.length} / {visibleTags.length} 件</span>
										{#if markedGroups.length === 1}
											<button
												type="button"
												class="tool-button"
												data-testid="tag-read-only-marks"
												onclick={() => openGroupSettings(markedGroups[0].id)}
											>
												{markedLabel}
											</button>
										{:else if markedGroups.length > 1}
											<Menu label={READ_ONLY_MARK_LABEL}>
												{#snippet trigger(props)}
													<button
														type="button"
														class="tool-button"
														data-testid="tag-read-only-marks"
														{...props}
													>
														{markedLabel}
													</button>
												{/snippet}
												{#each markedGroups as group (group.id)}
													<MenuItem
														label="{group.connectionName} / {group.name}（{group.count} 件）"
														onSelect={() => openGroupSettings(group.id)}
													/>
												{/each}
											</Menu>
										{/if}
									</div>
									{#if canWrite && hubStatus !== null && !gridEditAllowed}
										<!-- T18-3e: ロックの説明バナー - `hubStatus` 取得前
											（`null`）は誤って「稼働中」と表示しないよう、取得済みの
											ときだけ出す（実装指示「稼働中は編集不可で…バナー/無効表示」）。
											#341: ローカル管理中は収集中でも表編集できるので、このバナーは
											ロックダウン済み + 稼働中のときだけ出る。 -->
										<p class="note" data-testid="tag-grid-edit-locked-note">
											ロックダウン後は収集稼働中に表編集はできません（収集を停止すると表編集を有効にできます）。
										</p>
									{/if}
									{#if canWrite && gridEditMode && pendingCellEdits.length > 0}
										<!-- T18-3e: 保留中のセル編集バー（`tag-bulk-bar` と同じ帯パターン）。
											「保存」は preflight（dry-run）を挟んでから確認パネルを開く
											（`handleSaveGridEdits`）。件数は「実際に値が変わる行数」
											（`cellEditBatch.diffRows`）- 元に戻した編集は保留バッファには
											残るが、この件数には含めない。 -->
										<div class="onboarding-banner" data-testid="tag-cell-edit-bar">
											<span>保留中の編集 {cellEditBatch.diffRows.length} 件</span>
											<button
												type="button"
												data-testid="tag-cell-edit-save"
												disabled={cellEditValidating || cellEditBatch.rows.length === 0}
												onclick={handleSaveGridEdits}
											>
												{cellEditValidating ? '確認中…' : '保存'}
											</button>
											<button
												type="button"
												class="secondary"
												data-testid="tag-cell-edit-discard"
												disabled={cellEditValidating || cellEditApplying}
												onclick={discardGridEdits}
											>
												破棄
											</button>
										</div>
									{/if}
									{#if canWrite && cellEditPanelOpen}
										<!-- T18-3e: 保存前の差分確認パネル（`tag-bulk-confirm-panel` と同じ
											`.confirm-panel`/`.preview-table` を流用）。preflight
											（`dryRun: true`）の結果はエラー行表示にのみ使い、差分自体は
											クライアント側の `cellEditBatch.diffRows`（`tagCellEdit.ts`）を
											表示する。 -->
										<div class="confirm-panel" data-testid="tag-cell-edit-confirm-panel">
											<p class="confirm-title">表編集の保存内容を確認</p>
											<p class="note">対象 {cellEditBatch.diffRows.length} 件</p>
											<div class="preview-wrap">
												<table class="preview-table">
													<thead>
														<tr>
															<th>ID</th>
															<th>名前</th>
															<th>変更内容</th>
														</tr>
													</thead>
													<tbody>
														{#each cellEditBatch.diffRows.slice(0, PREVIEW_DISPLAY_LIMIT) as row (row.id)}
															<tr>
																<td>{row.id}</td>
																<td>{row.name}</td>
																<td>{formatCellEditDiffs(row.diffs)}</td>
															</tr>
														{/each}
													</tbody>
												</table>
											</div>
											{@render previewLimitNote(cellEditBatch.diffRows.length)}
											{#if cellEditValidationResult}
												{@render bulkRowErrors(cellEditValidationResult)}
											{/if}
											{#if cellEditValidatedFresh}
												<NewlyWritableNotice
													newlyWritable={cellEditValidationResult?.newlyWritable}
												/>
											{/if}
											<div class="actions" use:keepToastsClear>
												<button
													type="button"
													data-testid="tag-cell-edit-apply"
													disabled={!cellEditValidatedFresh || cellEditApplying}
													onclick={handleApplyGridEdits}
												>
													この内容で保存を適用
												</button>
												<button
													type="button"
													class="secondary"
													data-testid="tag-cell-edit-cancel-confirm"
													onclick={cancelCellEditConfirm}
													disabled={cellEditApplying}
												>
													閉じる
												</button>
											</div>
										</div>
									{/if}
									{#if canWrite && selectedIds.size > 0}
										<!-- T18-3b: 選択が1件以上のときだけ出す一括操作バー
											（`confirmCtaHref` バナーと同じ帯パターン）。文言は既存トースト/
											ボタン名と部分文字列でも被らないものにしてある（PR #135 の教訓、
											`handleApplyBulk`/成功トーストのコメント参照）。 -->
										<div class="onboarding-banner" data-testid="tag-bulk-bar">
											<span>選択 {selectedIds.size} 件</span>
											<button
												type="button"
												data-testid="tag-bulk-enable-open"
												onclick={() => openBulkPanel('enable')}
											>
												一括で有効化
											</button>
											<button
												type="button"
												class="secondary"
												data-testid="tag-bulk-disable-open"
												onclick={() => openBulkPanel('disable')}
											>
												一括で無効化
											</button>
											<button
												type="button"
												class="secondary"
												data-testid="tag-bulk-move-open"
												disabled={selectedTagsMixedKind}
												title={selectedTagsMixedKind
													? '種別（plc/computed/internal）が混在する選択ではグループ移動できません'
													: undefined}
												onclick={() => openBulkPanel('move')}
											>
												グループへ一括移動
											</button>
											<button
												type="button"
												class="secondary"
												data-testid="tag-bulk-offset-copy-open"
												onclick={() => openBulkPanel('offset-copy')}
											>
												オフセットコピー
											</button>
											<button
												type="button"
												class="danger"
												data-testid="tag-bulk-delete-open"
												onclick={() => openBulkPanel('delete')}
											>
												一括で削除
											</button>
											<button
												type="button"
												class="secondary"
												data-testid="tag-bulk-clear-selection"
												onclick={() => (selectedIds = new Set())}
											>
												選択解除
											</button>
										</div>
									{/if}
									{#if canWrite && bulkAction !== null && bulkAction !== 'offset-copy'}
										{@const actionLabel =
											bulkAction === 'enable'
												? '選択タグを一括で有効化'
												: bulkAction === 'disable'
													? '選択タグを一括で無効化'
													: bulkAction === 'move'
														? '選択タグをグループへ一括移動'
														: '選択タグを一括削除'}
										<!-- T18-3b: 適用前に対象件数・差分を確認するパネル。連続登録/CSVの
											`.preview-table`/`.confirm-panel` をそのまま流用する（既存
											プレビュー表示との視覚的な一貫性を優先し、新規スタイルは足さない）。
											T19 S2-c1: `delete` は差分表ではなく確認文言（`formatTagsBulkDeleteConfirmMessage`）
											を表示するだけ - 対象は選択タグの id そのもので「変更前/変更後」の
											概念が無いため。 -->
										<div class="confirm-panel" data-testid="tag-bulk-confirm-panel">
											<p class="confirm-title">{actionLabel}</p>
											{#if bulkAction === 'move'}
												<label class="field">
													移動先グループ
													<select
														bind:value={bulkTargetGroupId}
														data-testid="tag-bulk-target-group"
													>
														<option value="" disabled>選択してください</option>
														{#each bulkMoveGroupOptions as group (group.id)}
															<option value={String(group.id)}>{group.name}</option>
														{/each}
													</select>
												</label>
											{/if}
											{#if bulkAction === 'delete'}
												<p
													class="note bulk-delete-message"
													data-testid="tag-bulk-delete-confirm-message"
												>
													{formatTagsBulkDeleteConfirmMessage(selectedTags.length)}
												</p>
											{:else if bulkSummary}
												<p class="note">
													対象 {bulkSummary.targetCount} 件・変更 {bulkSummary.changedCount} 件
												</p>
												<div class="preview-wrap">
													<table class="preview-table">
														<thead>
															<tr>
																<th>ID</th>
																<th>名前</th>
																<th>変更前</th>
																<th>変更後</th>
															</tr>
														</thead>
														<tbody>
															{#each bulkSummary.rows.slice(0, PREVIEW_DISPLAY_LIMIT) as row (row.id)}
																<tr>
																	<td>{row.id}</td>
																	<td>{row.name}</td>
																	<td>{bulkFieldDisplay(bulkAction, row.from)}</td>
																	<td>{bulkFieldDisplay(bulkAction, row.to)}</td>
																</tr>
															{/each}
														</tbody>
													</table>
												</div>
												{@render previewLimitNote(bulkSummary.rows.length)}
											{:else if bulkAction === 'move'}
												<p class="hint">移動先グループを選択してください。</p>
											{/if}
											{#if bulkResult}
												{@render bulkRowErrors(bulkResult)}
											{/if}
											<div class="actions" use:keepToastsClear>
												<button
													type="button"
													data-testid="tag-bulk-apply"
													disabled={tagSaving || bulkTargetCount === 0}
													onclick={handleApplyBulk}
												>
													この内容で一括反映
												</button>
												<button
													type="button"
													class="secondary"
													data-testid="tag-bulk-cancel"
													onclick={closeBulkPanel}
													disabled={bulkApplying}
												>
													キャンセル
												</button>
											</div>
										</div>
									{/if}
									{#if canWrite && bulkAction === 'offset-copy'}
										<!-- T20 ②b（docs/hub/banto-hub-t20-design.md §3.2）: enable/disable/move/
											delete の確認パネル（`tag-bulk-confirm-panel`、上記）とは別立ての
											専用パネル - こちらは「更新」ではなく `createTagsBatch` による
											「新規作成」で、構造体登録②a（`struct-reg-*`）と同じ
											「プレビュー→検証(dry-run)→登録」の2段階フローを持つため。 -->
										<div class="confirm-panel" data-testid="tag-bulk-offset-copy-panel">
											<p class="confirm-title">選択タグをオフセットコピー</p>
											<label class="field">
												オフセット（ワード数）
												<input
													type="number"
													step="1"
													min="1"
													bind:value={bulkOffsetWords}
													placeholder="100"
													data-testid="tag-bulk-offset-copy-words"
												/>
												<span class="hint">
													正の整数を指定してください（例: 100 → D3000 起点のタグ群を D3100
													起点へ複製）。
												</span>
											</label>

											{#if bulkOffsetCopyResult}
												<h4>プレビュー（{bulkOffsetCopyResult.rows.length}件）</h4>
												<div class="preview-wrap">
													<table
														class="preview-table"
														data-testid="tag-bulk-offset-copy-preview-table"
													>
														<thead>
															<tr>
																<th>#</th>
																<th>元の名前</th>
																<th>元のアドレス</th>
																<th>コピー先名前</th>
																<th>コピー先アドレス</th>
															</tr>
														</thead>
														<tbody>
															{#each bulkOffsetCopyResult.rows.slice(0, PREVIEW_DISPLAY_LIMIT) as row, i (row.sourceId)}
																<tr
																	class={bulkOffsetCopyResult.errors.some(
																		(e) => e.sourceId === row.sourceId
																	)
																		? 'struct-row-collision'
																		: ''}
																>
																	<td>{i + 1}</td>
																	<td>{row.sourceName}</td>
																	<td>{row.sourceAddress}</td>
																	<td>{row.name}</td>
																	<td>{row.address}</td>
																</tr>
															{/each}
														</tbody>
													</table>
												</div>
												{@render previewLimitNote(bulkOffsetCopyResult.rows.length)}

												<!-- 検証の後は、同じことを下の一覧がより詳しく出す。 -->
												{#if bulkOffsetBecomesWritableCount > 0 && !(bulkOffsetCopyValidatedFresh && bulkOffsetCopyValidationResult?.newlyWritable?.groups.length)}
													<p
														class="warn"
														role="note"
														data-testid="tag-bulk-offset-copy-becomes-writable"
													>
														書き込み不可のタグ {bulkOffsetBecomesWritableCount}
														件のコピーは、書き込めるようになります。
													</p>
												{/if}

												{#if bulkOffsetCopyResult.errors.length > 0}
													<div class="struct-collisions" data-testid="tag-bulk-offset-copy-errors">
														<p class="err">
															算出できないアドレス、または名前/アドレスが重複しているタグがあります。修正してください。
														</p>
														<ul>
															{#each bulkOffsetCopyResult.errors as e, i (i)}
																<li>{e.sourceName}（{e.sourceAddress}）: {e.message}</li>
															{/each}
														</ul>
													</div>
												{/if}
											{/if}

											{#if bulkOffsetCopyValidationResult}
												{@render batchRowErrors(bulkOffsetCopyValidationResult)}
											{/if}

											{#if bulkOffsetCopyValidatedFresh}
												<NewlyWritableNotice
													newlyWritable={bulkOffsetCopyValidationResult?.newlyWritable}
												/>
											{/if}
											<div class="actions" use:keepToastsClear>
												<button
													type="button"
													data-testid="tag-bulk-offset-copy-validate"
													onclick={handleValidateBulkOffsetCopy}
													disabled={bulkOffsetCopyApplying ||
														bulkOffsetCopyValidating ||
														!bulkOffsetIsPositiveInteger ||
														!bulkOffsetCopyTagInputs}
													title={bulkOffsetIsPositiveInteger
														? undefined
														: BULK_OFFSET_INVALID_REASON}
												>
													検証
												</button>
												<button
													type="button"
													data-testid="tag-bulk-offset-copy-apply"
													onclick={handleApplyBulkOffsetCopy}
													disabled={bulkOffsetCopyApplying ||
														!bulkOffsetIsPositiveInteger ||
														!bulkOffsetCopyValidatedFresh}
													title={bulkOffsetIsPositiveInteger
														? undefined
														: BULK_OFFSET_INVALID_REASON}
												>
													この内容でコピー
												</button>
												<button
													type="button"
													class="secondary"
													data-testid="tag-bulk-offset-copy-cancel"
													onclick={closeBulkPanel}
													disabled={bulkOffsetCopyApplying}
												>
													キャンセル
												</button>
											</div>
											{#if bulkOffsetCopyTagInputs && !bulkOffsetCopyValidatedFresh}
												<span class="hint">
													先に「検証」を実行してください（内容を変更すると再検証が必要）。
												</span>
											{/if}
										</div>
									{/if}
									{#if confirmCtaHref}
										<!-- T18-4c（docs/hub/banto-hub-t18-design.md「T18-4c 確認導線」）: 新規/
											複製/編集/連続登録/CSV取り込み/一括更新のいずれの成功後にも、
											サイドバー探索なしでその対象タグの値・品質・時刻へ1クリックで
											移動できるよう案内する。文言はどの成功トースト（`作成しました`
											`更新しました`/`削除しました`/一括登録・一括更新の件数付き文言）
											とも部分一致しないようにしてある - `page.getByText('作成しました')`
											等（`e2e/tests-banto-hub/banto-hub-tags-form.spec.ts`/
											`banto-hub-tags-p0-2-preflight.spec.ts`）がトーストと二重ヒットして
											strict mode violation になっていた実測回帰（2026-08-12、PR #135
											CI）の再発防止。 -->
										<div class="onboarding-banner">
											<span>タグ一覧で値・品質・時刻を確認できます。</span>
											<!-- #1255: 同じページの中の遷移なので、前の検索語が残ると新しいタグの行が隠れる。
											押したときに検索語を消す（遷移は止めない。未保存の確認で取り消される
											場合も検索語が消えるだけで害は小さいので onclick にした）。 -->
											<a
												class="onboarding-cta"
												href={confirmCtaHref}
												onclick={() => (searchQuery = '')}
											>
												確認: 値・品質・時刻を見る
											</a>
											<button
												type="button"
												class="secondary"
												onclick={() => (confirmCtaHref = null)}
											>
												閉じる
											</button>
										</div>
									{/if}
									<p class="note">
										{#if !canWrite}
											閲覧のみ（編集には編集者以上の権限が必要です）。
										{:else if insertArmed}
											<!--
													#342 段階C: 「一覧から挿入」が ON の間だけ出す状態表示
													（トグルはペイン側にあるため、グリッド側にも1つだけ
													意味が変わっていることを出す）。
												-->
											<span class="insert-armed-badge" data-testid="tag-insert-armed-badge">
												一覧から挿入:
												行をクリックすると式欄のキャレット位置にそのタグの完全名が入ります（Esc
												で解除。淡色の行は自タグ・式で表せない名前・文字列型・循環になる参照で挿入できません）。
											</span>
										{:else if gridEditMode}
											セルをダブルクリックまたは選択して直接編集できます（Excel等からの貼り付けにも対応）。行を開くにはダブルクリックしてください。「保存」を押すまで反映されません。
										{:else if selectionMode}
											行をクリックすると選択の切り替えになります（編集は「複数選択を終了」してから）。
										{:else}
											行をクリックすると編集パネルが開きます。
										{/if}
									</p>
									<!--
										T18-1（TAG-UX-C 6点目、docs/hub/banto-hub-desktop-plan.md §9.4）:
										初期読込中・初期読込失敗・再読込中(stale)・再読込失敗(stale)・
										真の空・検索/ツリーフィルタ0件・通常表示を区別する。
										「通信失敗をタグ0件と表示しない」ため、`loadError` が立って
										いる間は空のBantoGridも「タグがありません」も出さない
										（stale があれば一覧の上にバナー、無ければ再試行のみ）。
									-->
									{#if loading && tags.length === 0 && !loadError}
										<p class="loading">読み込み中…</p>
									{:else if loadError && tags.length === 0}
										<div class="empty-state">
											<p class="err">{loadError}</p>
											<button type="button" onclick={() => void reload()} disabled={loading}>
												{loading ? '再試行中…' : '再試行'}
											</button>
										</div>
									{:else}
										{#if loading}
											<p class="loading">再読込中…</p>
										{:else if loadError}
											<div class="reload-banner">
												<span class="err">{loadError}</span>
												<button type="button" class="secondary" onclick={() => void reload()}>
													再試行
												</button>
												<span class="hint">前回の読込内容を表示しています。</span>
											</div>
										{/if}
										{#if tags.length === 0}
											<!--
												T18-2d（TAG-UX-A「空状態を…不足する前工程と移動ボタンを示す」）:
												連鎖する前工程（PLC接続→収集グループ）のうち欠けているものを
												案内する。connections/groups が両方揃っていれば通常の空表示。

												T19 S1-d（UX-30、2026-09-03）: 旧 `/plc-connections`・
												`/collection-groups` 画面の削除に伴い、CTA を画面遷移
												（`<a href>`）からその場で Drawer を開くボタンへ差し替えた
												（`openConnectionCreateDrawer`/`openGroupCreateDrawer` は
												既存のツリー右クリックメニューと同じ関数 - 新しい実装は
												持たない）。旧画面の「新規作成」ボタンは `canWrite` 限定
												だった（削除前の `plc-connections/+page.svelte` 参照）ので、
												ここも `canWrite` で同じ権限に揃える - viewer には作成ボタン
												を出さず、案内文のみにする（既存の権限判定を緩めない）。
											-->
											<div class="empty-state">
												{#if connections.length === 0}
													<p class="note">先に PLC接続 を作成してください。</p>
													{#if canWrite}
														<button
															type="button"
															class="onboarding-cta"
															onclick={() => openConnectionCreateDrawer()}
														>
															PLC接続を作成
														</button>
													{/if}
												{:else if groups.length === 0}
													<p class="note">先に 収集グループ を作成してください。</p>
													{#if canWrite}
														<button
															type="button"
															class="onboarding-cta"
															onclick={() => openGroupCreateDrawer()}
														>
															収集グループを作成
														</button>
													{/if}
												{:else}
													<p class="note">
														タグがありません。上の「タグを追加」から追加してください。
													</p>
												{/if}
											</div>
										{:else if filteredTags.length === 0}
											<p class="note">条件に一致するタグがありません。</p>
										{:else}
											<div class="grid-wrap">
												<!--
													T18-3e: `@banto/grid-svelte` の `GridState`
													（`node_modules/@banto/grid-svelte/src/state.svelte.ts`）は
													コンストラクタで受け取った `columns` を private フィールドへ
													一度だけ固定し（`this.order` も初期化時の列 id 一覧のまま）、
													以後 `columns` prop が差し替わっても再構築しない
													（`BantoGrid.svelte` の `const gridState = externalState ??
													new GridState(columns, ...)` は素の `const` - プロパティ変更で
													再実行されるリアクティブな式ではない）。そのため
													`gridEditMode` の変化で `columns` の中身（`editable`/
													`unit`・`decimals` 列の有無）を変えても、BantoGrid 側は
													初回マウント時の列定義のまま更新されない。
													`{#key gridEditMode}` でモード切替のたびに BantoGrid
													自体を作り直し（アンマウント→再マウント）、新しい
													`columns` で `GridState` を最初から組み立て直させることで
													回避する - grid-svelte 本体は変更しない制約の中で確実に
													列定義を反映させる標準的な Svelte パターン。表編集モードの
													ON/OFF は頻繁な操作ではないため、切替時に列幅ドラッグ・
													ソート・フィルタ・スクロール位置がリセットされるのは
													許容できるコストと判断した。
												-->
												{#key gridEditMode}
													<BantoGrid
														rows={gridDisplayRows}
														{columns}
														getRowId={(t) => t.id}
														onRowContextMenu={handleRowContextMenu}
														onRowClick={canWrite
															? insertArmed
																? handleInsertRowClick
																: selectionMode
																	? toggleSelectRow
																	: selectTag
															: undefined}
														rowClass={tagRowClass}
														onCellEdit={canWrite && gridEditMode ? handleGridCellEdit : undefined}
														onRangePaste={canWrite && gridEditMode
															? handleGridRangePaste
															: undefined}
													/>
												{/key}
											</div>
										{/if}
									{/if}
								</div>
							{:else}
								{@render settingsPane()}
							{/if}
						{/snippet}
					</Tabs>
				</div>
			</div>
		</ThreePaneDock>
	</div>
</div>

<!--
	#1179 PR3a: 中央の「設定」タブ（接続先・収集グループ）。フォームは
	`ConnectionDrawer`/`CollectionGroupDrawer` の再設定フォームを外枠なしで埋め込む
	（`embedded`） - dirty 判定・読み取り専用（閲覧者は `canWrite` が無いので読み取り
	専用）・保存（閉じない）・削除（再読込を待ってから `onClose`）は Drawer と同じ
	実装をそのまま使う。保存・削除の後は Drawer と同じ `reload()`。削除で対象が
	消えると、URL から状態を決める `$effect` が「すべて」へ戻す。
	接続先の設定には、配下の収集グループの一覧（押すとそのグループの「設定」へ）と
	「収集グループを追加」（既存の作成のモーダル）を付ける。グループの公開設定はフォームと独立して保存する。
-->
<!-- #1253: 下のログのパネル（`ThreePaneDock` の追加パネル `log`。タグモニタと同じ部品）。 -->
<!--
	#1255 段階 ②: 表の「現在値」「品質」の列のセル（`columns` の `render`）。色分けと
	「未確認」・SIM のバッジはタグモニタに合わせる。値は購読のマップを描画の中で読むので、
	更新で行・選択・保留中の編集を作り直さない。
-->
{#snippet valueCell(row: Tag)}
	{@const cell = qualityCell(row)}
	<span class="value-cell quality-{cell.qualityClass}" data-testid="tag-value-cell">
		{cell.value}
		{#if connectionForGroupId(String(row.collectionGroupId))?.simulation}
			<span class="sim-badge" title="シミュレーション接続（実機ではありません）">⚠ SIM</span>
		{/if}
	</span>
{/snippet}

{#snippet qualityCellView(row: Tag)}
	{@const cell = qualityCell(row)}
	<span
		class="value-cell quality-{cell.qualityClass}"
		data-testid="tag-quality-cell"
		title={cell.qualityTitle}
	>
		{cell.qualityLabel}
	</span>
{/snippet}

{#snippet logPanel()}
	<LogPanel feed={logFeed} />
{/snippet}

<!-- #1254: 値を見張る窓（`ThreePaneDock` の追加パネル `watch`）。 -->
{#snippet watchPanel()}
	<WatchPanel
		rows={watchRows}
		status={watchStream.status}
		onRemove={(id) => applyWatchOp({ kind: 'remove', id })}
		onClear={() => applyWatchOp({ kind: 'clear' })}
		onResume={watchStream.resume}
		saveStatus={watchStatus}
		onRetrySave={() => watchStore.retryNow()}
	/>
{/snippet}

<!--
	予約の仮想接続（`calc`/`mem`、`protocol === 'virtual'`）は、編集者でも接続先の
	設定を読み取り専用にする（右クリックのメニューが再設定・削除を出さないのと同じ。
	サーバーも予約の接続の更新・削除を断る）。配下の収集グループの一覧と追加は残す。
-->
{#snippet settingsPane()}
	<div class="settings-pane" data-testid="tag-settings-pane" tabindex="-1">
		{#if settingsConnection}
			<h3 class="settings-title">接続先「{settingsConnection.name}」の設定</h3>
			<ConnectionDrawer
				bind:this={connectionSettingsForm}
				embedded
				open
				connection={settingsConnection}
				existingNames={connections.map((c) => c.name)}
				{connections}
				{groups}
				{tags}
				readOnly={!canWrite || isVirtualConnection(settingsConnection)}
				onClose={() => {}}
				onSaved={handleConnectionDrawerSaved}
				onDeleted={handleConnectionDrawerDeleted}
			/>
			<section class="settings-groups" aria-labelledby="tag-settings-groups-title">
				<h4 id="tag-settings-groups-title">収集グループ</h4>
				{#if settingsChildGroups.length === 0}
					<p class="hint">この接続先には収集グループがありません。</p>
				{:else}
					<ul class="settings-group-list">
						{#each settingsChildGroups as group (group.id)}
							<li>
								<button
									type="button"
									class="link-button"
									onclick={() =>
										requestView({ target: { type: 'group', id: group.id }, tab: activeTab })}
								>
									{group.name}
								</button>
								<span class="hint">
									{group.periodMs}ms{group.enabled ? '' : '・無効'}{isReadOnlyGroup(group)
										? '・読み取り専用'
										: ''}
								</span>
							</li>
						{/each}
					</ul>
				{/if}
				{#if canWrite}
					<button
						type="button"
						class="secondary"
						onclick={() => openGroupCreateDrawer(settingsConnection.id)}
					>
						収集グループを追加
					</button>
				{/if}
			</section>
		{:else if settingsGroup}
			<h3 class="settings-title">収集グループ「{settingsGroup.name}」の設定</h3>
			<CollectionGroupDrawer
				bind:this={groupSettingsForm}
				embedded
				open
				group={settingsGroup}
				existingNames={groups.map((g) => g.name)}
				{connections}
				{tags}
				readOnly={!canWrite}
				onClose={() => {}}
				onSaved={handleGroupDrawerSaved}
				onDeleted={handleGroupDrawerDeleted}
			/>
			{#key settingsGroup.id}
				{#if !isDbSourceGroup(settingsGroup)}
					<GroupWritePermissionPanel
						groupId={settingsGroup.id}
						groupName={settingsGroup.name}
						{canWrite}
						{reloadCount}
						onChanged={reload}
					/>
				{/if}
				<GroupPublicationPanel
					groupId={settingsGroup.id}
					groupName={settingsGroup.name}
					{canWrite}
				/>
			{/key}
		{:else}
			<p class="loading">読み込み中…</p>
		{/if}
	</div>
{/snippet}

{#if treeContextMenu}
	<TreeContextMenu
		x={treeContextMenu.x}
		y={treeContextMenu.y}
		items={treeContextMenu.items.map((action) => ({
			id: action.kind,
			label: action.label,
			// S3: `TreeContextMenuItemAction` に `disabled`/`disabledReason` を
			// 持つ variant は無くなった（S1 の postgres グループ作成禁止ガードは
			// 撤去済み - `tagTreeContextMenu.ts` 参照）ため、メニュー項目は
			// 常時有効のまま。
			onSelect: () => activateTreeContextMenuAction(action)
		}))}
		onClose={closeTreeContextMenu}
	/>
{/if}

{#if watchRowMenu}
	<TreeContextMenu
		x={watchRowMenu.x}
		y={watchRowMenu.y}
		items={[
			{
				id: 'watch-add',
				label:
					watchRowMenu.ids.length > 1
						? `見張りに足す（${watchRowMenu.ids.length} 件）`
						: '見張りに足す',
				onSelect: () => addWatchTags(watchRowMenu?.ids ?? [])
			},
			...(opcUaNamespaceUri === null
				? []
				: [
						{
							id: 'opcua-nodeid-copy',
							label: 'OPC UA の NodeId をコピー',
							disabled: opcUaNodeIdsFor(watchRowMenu.ids).length === 0,
							title:
								opcUaNodeIdsFor(watchRowMenu.ids).length === 0
									? 'OPC UA に出るタグがありません（string 型のタグは出ません）'
									: undefined,
							onSelect: () => void copyOpcUaNodeIds(watchRowMenu?.ids ?? [])
						}
					])
		]}
		onClose={closeWatchRowMenu}
	/>
{/if}

<!--
	T18-6d: 接続/収集グループの管理 Drawer。単独ページ（`/plc-connections`/
	`/collection-groups`）と全く同じ部品・同じ渡し方 - このページの右クリック
	メニューから開く以外の違いはない。
-->
<ConnectionDrawer
	open={connectionDrawerOpen}
	connection={connectionDrawerTarget}
	existingNames={connections.map((c) => c.name)}
	{connections}
	{groups}
	{tags}
	requestDelete={connectionDrawerRequestDelete}
	readOnly={connectionDrawerReadOnly}
	onClose={closeConnectionDrawer}
	onSaved={handleConnectionDrawerSaved}
	onDeleted={handleConnectionDrawerDeleted}
	focusFallback={resolveDrawerFocusFallback}
/>

<CollectionGroupDrawer
	open={groupDrawerOpen}
	group={groupDrawerTarget}
	existingNames={groups.map((g) => g.name)}
	{connections}
	{tags}
	presetPlcConnectionId={groupDrawerPresetConnectionId}
	requestDelete={groupDrawerRequestDelete}
	readOnly={groupDrawerReadOnly}
	onClose={closeGroupDrawer}
	onSaved={handleGroupDrawerSaved}
	onDeleted={handleGroupDrawerDeleted}
	focusFallback={resolveDrawerFocusFallback}
/>

<!--
	#342 段階C（2026-09-15 オーナー決定）: 新規登録（`drawerMode === 'create'`
	- 複製もここに含む、上の `openDuplicateDrawer` コメント参照）のフォーム
	本体。広幅では #375 と同じ型で非モーダルの右ペイン（`.edit-pane`）へ、
	狭幅では従来どおり中央モーダル（下の `<Modal>`）から呼ぶため snippet に
	切り出した。**中身は移動しただけで無変更** - 「保存して次を追加」/「登録して
	閉じる」の挙動・複製元差分パネル・preflight 表示は一切変えていない。
-->
{#snippet createFormBody()}
	<form
		class="drawer-section"
		onsubmit={(e) => {
			e.preventDefault();
			// T18-2c: どちらのボタンが送信を起こしたかは
			// `SubmitEvent.submitter` から判定する - `undefined`/`null`
			// （submitter を返さない実装での Enter 実装送信等）の場合は
			// DOM 上で先に置いた「保存して次を追加」（closeAfterSave=false）を
			// 既定にする。`handleCreate` 側のコメントも参照。
			const submitter = (e as SubmitEvent).submitter;
			void handleCreate(submitter?.id === 'create-register-close');
		}}
	>
		{#if duplicateSource}
			<!--
					T18-3a（docs/hub/banto-hub-t18-design.md「T18-3a タグ複製」、
					TAG-UX-D 前半「保存前に複製元との差分と外部名を確認できる」）:
					複製元タグと複製後フォームのフィールド単位差分。既存の
					revision 競合パネル（`.conflict-panel`/`.preview-table`、下の
					`{:else if drawerMode === 'edit'}` 側参照）と同じマークアップを
					流用し、新規 CSS は追加しない - 列見出しだけ「あなたの入力/
					サーバー最新」ではなく「複製元/複製後」に読み替える。
				-->
			<div class="conflict-panel">
				<h4 class="conflict-title">複製元との差分</h4>
				<p class="note">複製元: {externalNameForTag(duplicateSource)}</p>
				{#if duplicateBecomesWritable}
					<p class="warn" role="note" data-testid="tag-duplicate-becomes-writable">
						複製元は書き込み不可ですが、新しいタグは書き込めるようになります。
					</p>
				{/if}
				{#if duplicateDiff && duplicateDiff.length === 0}
					<p class="note">複製元と同じ内容です（名前・アドレスも含め差分はまだありません）。</p>
				{:else if duplicateDiff}
					<table class="preview-table">
						<thead>
							<tr>
								<th>項目</th>
								<th>複製元</th>
								<th>複製後</th>
							</tr>
						</thead>
						<tbody>
							{#each duplicateDiff as f (f.key)}
								<tr>
									<td>{f.label}</td>
									<td>{f.local}</td>
									<td>{f.server}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				{/if}
			</div>
		{/if}
		{@render tagFields(
			createForm,
			createErrors,
			createDetailOpen,
			createAddressPreflight,
			() => {
				// 2026-09-01 オーナー要望: アドレス欄の入力に追従して名前欄を
				// プリフィルする（`createNameTouched` が false の間だけ、
				// `#lib/banto/tagNamePrefill.ts` 参照）。`scheduleAddressPreflight`
				// より先に行うことで、プリフィルで名前欄が埋まった直後の
				// 入力から preflight の実行条件（`form.name.trim() !== ''`、
				// 下の `scheduleAddressPreflight` 定義参照）を満たせるように
				// する。
				const nextName = nextTagNameOnAddressChange(
					createForm.tagKind === 'plc',
					createForm.address,
					createNameTouched
				);
				if (nextName !== null) createForm.name = nextName;
				scheduleAddressPreflight(createForm, 'create');
			},
			() => {
				// 名前欄をユーザーが直接編集した合図 - 以後はアドレス入力に
				// 追従させない（`createNameTouched` 宣言のコメント参照）。
				createNameTouched = true;
			},
			// T19 S1-c（UX-33）: `createGroupLocked` 宣言のコメント参照。
			createGroupLocked,
			createDescribeState,
			() => void runDescribeGroup(createForm.collectionGroupId, 'create'),
			createExprFieldHandlers(),
			// R2b-2d: 解析の API が返した「書き込める領域か」（`undefined` = 判定不能）。
			formWritableArea,
			undefined,
			undefined,
			createWriteRoutes
		)}
		<div class="actions" use:keepToastsClear>
			<!--
					T18-2c（TAG-UX-2「作成後は『保存して次を追加』と『保存して閉じる』を
					分け…」）: 「保存して次を追加」を先に置き、Enter 押下時の既定
					送信ボタンにする（`handleCreate` のコメント参照）。
				-->
			<button
				type="submit"
				id="create-register-next"
				disabled={isDrawerBusy() || tagSaving || groups.length === 0}
			>
				保存して次を追加
			</button>
			<button
				type="submit"
				id="create-register-close"
				class="secondary"
				disabled={isDrawerBusy() || tagSaving || groups.length === 0}
			>
				保存して閉じる
			</button>
		</div>
		{#if groups.length === 0}
			<p class="note">
				先に 収集グループ を1件以上登録してください。
				<!-- T19 S1-d（UX-30、2026-09-03）: 上の empty-state と同じ理由で
					     `/collection-groups` への遷移をその場で Drawer を開くボタンへ
					     差し替えた。 -->
				<button type="button" class="onboarding-cta" onclick={() => openGroupCreateDrawer()}>
					収集グループを作成
				</button>
			</p>
		{/if}
	</form>
{/snippet}

<!--
	T19 S1-b（UX-31、docs/hub/banto-hub-t19-design.md §3.2「作成は前後関係を
	必要としない一方向の作業なので中央モーダルで集中させる」）: タグの
	新規登録を中央モーダル（`Modal.svelte`）へ切り出した名残。

	#342 段階C（2026-09-15 オーナー決定）で、広幅では新規登録も非モーダルの
	右ペイン（上の `.edit-pane`）へ移した - 式を書きながら一覧の行をクリック
	して完全名を挿入する、という段階Cの本題が非モーダルでしか成立しないため。
	**この `<Modal>` は狭幅（`createInModal`）のフォールバック専用**になった:
	400px 幅に固定 480px のペインを並べる余地が無いのは `edit`/`continuous`
	の `<Drawer>` フォールバックと同じ理由で、その幅では UX-31 の「作成は
	中央モーダル」という判断も引き続き有効。`onclose`/`onRequestClose` は
	既存の `closeDrawer`/`confirmDiscardIfNeeded` をそのまま共有する
	（破棄確認・busy 中クローズ抑止のロジックは変えない）。#376 の
	`dirty`/`onBlockedClose` の誤爆ガードもそのまま効く。
-->
<Modal
	open={createInModal}
	title={drawerTitle}
	width="560px"
	onclose={closeDrawer}
	onRequestClose={confirmDiscardIfNeeded}
	dirty={drawerMode === 'create' && isDrawerDirty()}
	onBlockedClose={notifyBlockedClose}
	focusFallback={resolveDrawerFocusFallback}
>
	{#if drawerMode === 'create' && canWrite}
		{@render createFormBody()}
	{/if}
</Modal>

<!--
	#375（2026-09-15 オーナー決定）: 構造体展開・CSV 取り込みは一過性の
	ウィザードなのでモーダルの Drawer のまま。編集・連続登録は広幅では
	右ペイン（上の `.edit-pane`）へ移したが、**狭幅（`editInDrawer`）では
	従来どおりここへフォールバックする** - 400px 幅に固定 480px のペインを
	並べる余地が無いため。#376 で入れた `dirty`/`onBlockedClose` の誤爆
	ガードは4モードとも従来どおり効く。
-->
<Drawer
	open={drawerMode === 'struct' || drawerMode === 'csv' || editInDrawer}
	title={drawerTitle}
	width={drawerWidth}
	onclose={closeDrawer}
	onRequestClose={confirmDiscardIfNeeded}
	dirty={drawerMode !== null && drawerMode !== 'create' && isDrawerDirty()}
	onBlockedClose={notifyBlockedClose}
	focusFallback={resolveDrawerFocusFallback}
>
	{#if drawerMode === 'edit' && selected && canWrite}
		{@render editFormBody()}
	{:else if drawerMode === 'continuous' && canWrite}
		{@render continuousFormBody()}
	{:else if drawerMode === 'struct' && canWrite}
		<!--
			#325（2026-09-08 オーナー決定）: 64bit 型は modbus-tcp 接続配下の
			タグでのみ登録できる - `dataTypeOptionsFor` 参照（`tagFields` の
			単票フォームと同じ方針）。`structForm.collectionGroupId` は
			（下の select が disabled で示す通り）ツリーで選択済みグループに
			固定されるため、フィールドごとではなく構造体全体で1つの protocol。
		-->
		{@const structProtocol = connectionForGroupId(structForm.collectionGroupId)?.protocol}
		<div class="drawer-section">
			<p class="note">
				複数の異なるフィールド（名前・型）をまとめて登録します。<strong>自動割付</strong>は
				ベースアドレスから、各フィールドが占有するワード数（bit/i16/u16 は+1、i32/u32/f32
				は+2、i64/u64/f64 は+4、string は文字列長ぶん）だけずつ連続したアドレスへ割り付けます。<strong>
					手動割付
				</strong>は各フィールドのアドレスを個別に指定します。
			</p>
			{#if structForm.collectionGroupId !== ''}
				<!-- T19 S1-c（UX-33）と同じ理由 - openContinuousDrawer 参照。 -->
				<p class="note" data-testid="struct-reg-group-locked-note">
					「{groupName(Number(structForm.collectionGroupId))}」へ構造体登録します。
				</p>
			{/if}
			<div class="form-grid">
				<label class="field">
					対象グループ
					<select bind:value={structForm.collectionGroupId} disabled>
						<option value="" disabled>選択してください</option>
						{#each groupsFor('plc') as group (group.id)}
							<option value={String(group.id)}>{group.name}</option>
						{/each}
					</select>
				</label>
				<label class="field">
					割付モード
					<select bind:value={structForm.mode} data-testid="struct-reg-mode">
						<option value="auto">自動割付（ベースアドレスから連続）</option>
						<option value="manual">手動割付（各行アドレス指定）</option>
					</select>
				</label>
				{#if structForm.mode === 'auto'}
					<label class="field">
						ベースアドレス
						<input
							type="text"
							bind:value={structForm.baseAddress}
							placeholder={addressHelpFor(
								structProtocol,
								'u16',
								driverFor(structProtocol),
								driversLoaded
							).placeholder}
							data-testid="struct-reg-base-address"
						/>
						<span class="hint">
							ワード内のビット指定は使えません。ワードのアドレスを指定してください。
						</span>
					</label>
				{/if}
				<label class="field checkbox">
					<input type="checkbox" bind:checked={structForm.enabled} />
					有効
				</label>
			</div>

			<h4>フィールド</h4>
			<div class="struct-fields" data-testid="struct-reg-fields">
				{#each structForm.fields as field, i (field.id)}
					<div class="struct-field-row" data-testid={`struct-reg-field-row-${i}`}>
						<label class="field">
							フィールド名
							<input
								type="text"
								bind:value={field.name}
								placeholder={`field${i + 1}`}
								data-testid={`struct-reg-field-name-${i}`}
							/>
						</label>
						<label class="field">
							型
							<select bind:value={field.dataType} data-testid={`struct-reg-field-type-${i}`}>
								{#each dataTypeOptionsFor(structProtocol) as opt (opt.value)}
									<option value={opt.value}>{opt.label}</option>
								{/each}
							</select>
						</label>
						{@render dataType64BitHint(
							field.dataType,
							structProtocol === 'modbus-tcp',
							false,
							false
						)}
						{#if field.dataType === 'string'}
							<label class="field">
								文字列長（word数）
								<input
									type="number"
									min={MIN_STRING_LENGTH}
									max={MAX_STRING_LENGTH}
									bind:value={field.stringLength}
									data-testid={`struct-reg-field-strlen-${i}`}
								/>
							</label>
							<label class="field">
								文字コード
								<select
									bind:value={field.stringEncoding}
									data-testid={`struct-reg-field-strenc-${i}`}
								>
									<option value="utf8">UTF-8</option>
									<option value="shift_jis">Shift-JIS</option>
								</select>
							</label>
						{/if}
						{#if structForm.mode === 'manual'}
							<label class="field">
								アドレス
								<input
									type="text"
									bind:value={field.address}
									placeholder={addressHelpFor(
										structProtocol,
										field.dataType,
										driverFor(structProtocol),
										driversLoaded
									).placeholder}
									data-testid={`struct-reg-field-address-${i}`}
								/>
							</label>
						{/if}
						<button
							type="button"
							class="secondary"
							data-testid={`struct-reg-field-remove-${i}`}
							onclick={() => removeStructField(i)}
							disabled={structForm.fields.length <= 1}
						>
							この行を削除
						</button>
					</div>
				{/each}
				<button
					type="button"
					class="secondary"
					data-testid="struct-reg-field-add"
					onclick={addStructField}
				>
					+ フィールドを追加
				</button>
			</div>

			{#if groups.length === 0}
				<p class="note">
					先に 収集グループ を1件以上登録してください。
					<button type="button" class="onboarding-cta" onclick={() => openGroupCreateDrawer()}>
						収集グループを作成
					</button>
				</p>
			{/if}

			{#if structAllocation && !structAllocation.ok}
				<p class="err" data-testid="struct-reg-error">{structAllocation.error}</p>
			{:else if structAllocation?.ok}
				<h4>プレビュー（{structAllocation.rows.length}件）</h4>
				<div class="preview-wrap">
					<table class="preview-table" data-testid="struct-reg-preview-table">
						<thead>
							<tr>
								<th>#</th>
								<th>名前</th>
								<th>アドレス</th>
								<th>占有word数</th>
							</tr>
						</thead>
						<tbody>
							{#each structAllocation.rows as row, i (i)}
								<tr
									class={structCollisions.some((c) => c.index === i) ? 'struct-row-collision' : ''}
								>
									<td>{i + 1}</td>
									<td>{row.name}</td>
									<td>{row.address}</td>
									<td>{row.span.wordCount}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>

				{#if structCollisions.length > 0}
					<div class="struct-collisions" data-testid="struct-reg-collisions">
						<p class="err">アドレスまたは名前が重複しています。修正してください。</p>
						<ul>
							{#each structCollisions as c, i (i)}
								<li>{c.message}</li>
							{/each}
						</ul>
					</div>
				{/if}

				{#if structValidationResult}
					{@render batchRowErrors(structValidationResult)}
				{/if}

				{#if structValidatedFresh}
					<NewlyWritableNotice newlyWritable={structValidationResult?.newlyWritable} />
				{/if}
				<div class="actions">
					<button
						type="button"
						data-testid="struct-reg-validate"
						onclick={handleValidateStruct}
						disabled={isDrawerBusy() || structCollisions.length > 0 || !structTagInputs}
						title={!structTagInputs ? '割付エラーを解消してから検証してください' : undefined}
					>
						検証
					</button>
					<button
						type="button"
						data-testid="struct-reg-apply"
						onclick={handleApplyStruct}
						disabled={!structValidatedFresh || isDrawerBusy()}
					>
						登録
					</button>
					{#if !structValidatedFresh}
						<span class="hint">
							先に「検証」を実行してください（フォームを変更すると再検証が必要）。
						</span>
					{/if}
				</div>
			{/if}
		</div>
	{:else if drawerMode === 'csv' && canWrite}
		<div class="drawer-section">
			<!-- T18-3d: 「新規追加」/「既存更新」モード切替。文言は既存トースト/
				ボタン名と部分一致しないものにしてある（PR #135 の教訓）。 -->
			<div class="field csv-mode-field">
				<span class="csv-mode-label">インポートモード</span>
				<div class="csv-mode-options">
					<label>
						<input
							type="radio"
							name="csv-mode"
							value="create"
							checked={csvMode === 'create'}
							data-testid="tag-csv-mode-create"
							onchange={() => handleCsvModeChange('create')}
							disabled={isDrawerBusy()}
						/>
						新規追加
					</label>
					<label>
						<input
							type="radio"
							name="csv-mode"
							value="update"
							checked={csvMode === 'update'}
							data-testid="tag-csv-mode-update"
							onchange={() => handleCsvModeChange('update')}
							disabled={isDrawerBusy()}
						/>
						既存更新
					</label>
				</div>
			</div>

			{#if csvMode === 'create'}
				<p class="note">
					CSVファイル（列名ヘッダ付き・タグ登録フォームの項目と1:1対応、接続・グループは名前で参照 —
					存在しない名前はエラーになります。自動作成はしません）をアップロードすると、
					内容を検証してからプレビュー表示します。連続登録と同じく「検証 → 登録」の2段階です。
					<strong>新規追加モードでは既存タグは更新されません</strong>。
					エクスポートしたCSVをそのまま再インポートすると、全行が名前重複エラーになります
					（想定どおりの挙動です）。
				</p>
			{:else}
				<p class="note">
					既存タグを CSV で一括更新します。突き合わせは「接続＋グループ＋名前」で行い、
					一致した行のうち<strong>実際に値が変わる行だけ</strong>を更新します。
					<strong>CSV に無い既存タグは変更されません</strong>（暗黙の削除はしません）。 CSV
					にはあるが既存に無い名前の行は追加登録されません（新規追加モードを使ってください）。
				</p>
			{/if}

			<div class="actions">
				<button
					type="button"
					class="secondary"
					data-testid="tag-csv-template-download"
					onclick={handleDownloadCsvTemplate}
				>
					テンプレートをダウンロード
				</button>
			</div>

			<div class="field">
				<input
					type="file"
					accept=".csv"
					bind:this={csvFileInputEl}
					onchange={handleCsvFileChange}
					disabled={isDrawerBusy()}
				/>
			</div>

			{#if csvSizeError}
				<p class="err" data-testid="tag-csv-size-error">{csvSizeError}</p>
			{:else if csvRowLimitError}
				<p class="err" data-testid="tag-csv-row-limit-error">{csvRowLimitError}</p>
			{:else if csvParseResult && !csvParseResult.ok}
				<h4>エラー（{csvParseResult.errors.length}件）</h4>
				<p class="note">ファイルを修正して再アップロードしてください。</p>
				<div class="preview-wrap">
					{@render csvParseErrors(csvParseResult.errors)}
				</div>
				<div class="actions">
					<button
						type="button"
						class="secondary"
						data-testid="tag-csv-error-download"
						onclick={handleDownloadCsvErrorRows}
					>
						エラー行をCSVでダウンロード
					</button>
				</div>
			{:else if csvParseResult?.ok && csvParseResult.rows.length === 0}
				<p class="note">インポートする行がありません。</p>
			{:else if csvParseResult?.ok && csvMode === 'create'}
				<h4>プレビュー（{csvParseResult.rows.length}件）</h4>
				<div class="preview-wrap">
					<table class="preview-table">
						<thead>
							<tr>
								<th>行</th>
								<th>接続</th>
								<th>グループ</th>
								<th>名前</th>
								<th>アドレス</th>
								<th>データ型</th>
								<th>種別</th>
								<th>有効</th>
							</tr>
						</thead>
						<tbody>
							{#each csvParseResult.rows.slice(0, PREVIEW_DISPLAY_LIMIT) as row (row.lineNumber)}
								<tr>
									<td>{row.lineNumber}</td>
									<td>{row.connectionName}</td>
									<td>{row.groupName}</td>
									<td>{row.tag.name}</td>
									<td>{row.tag.address}</td>
									<td>{row.tag.dataType}</td>
									<td>{row.tag.tagKind ?? 'plc'}</td>
									<td>{row.tag.enabled ? 'はい' : 'いいえ'}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
				{@render previewLimitNote(csvParseResult.rows.length)}

				{#if csvValidationResult}
					{@render csvBatchRowErrors(csvValidationResult, csvParseResult.rows)}
				{/if}

				{#if csvValidatedFresh}
					<NewlyWritableNotice newlyWritable={csvValidationResult?.newlyWritable} />
				{/if}
				<div class="actions">
					<button type="button" onclick={handleValidateCsv} disabled={isDrawerBusy()}>検証</button>
					<button
						type="button"
						onclick={handleApplyCsv}
						disabled={!csvValidatedFresh || isDrawerBusy()}
					>
						登録
					</button>
					{#if !csvValidatedFresh}
						<span class="hint">
							先に「検証」を実行してください（ファイルを差し替えると再検証が必要）。
						</span>
					{/if}
				</div>
			{:else if csvParseResult?.ok && csvMode === 'update' && csvCanonicalByLine === null && csvParseResult.rows.length > 0}
				<p class="note" data-testid="tag-csv-update-resolving">アドレスを確認しています…</p>
			{:else if csvParseResult?.ok && csvMode === 'update' && csvUpdateClassification}
				<h4>差分プレビュー（{csvUpdateClassification.rows.length}件）</h4>
				<p class="note" data-testid="tag-csv-update-summary">
					追加 {csvUpdateClassification.addedCount} / 変更 {csvUpdateClassification.changedCount}
					/ 変更なし {csvUpdateClassification.unchangedCount} / エラー {csvUpdateClassification.errorCount}
					件
				</p>
				<div class="preview-wrap">
					<table class="preview-table">
						<thead>
							<tr>
								<th>行</th>
								<th>名前</th>
								<th>区分</th>
								<th>内容</th>
							</tr>
						</thead>
						<tbody>
							{#each csvUpdateClassification.rows.slice(0, PREVIEW_DISPLAY_LIMIT) as row (row.lineNumber)}
								<tr>
									<td>{row.lineNumber}</td>
									<td>{row.name}</td>
									<td>{csvUpdateCategoryLabel(row.category)}</td>
									<td>
										{#if row.category === 'changed'}
											{formatCsvUpdateDiffs(row.diffs)}
										{:else}
											{row.message ?? ''}
										{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
				{@render previewLimitNote(csvUpdateClassification.rows.length)}

				{#if csvUpdateClassification.errorCount > 0}
					<div class="actions">
						<button
							type="button"
							class="secondary"
							data-testid="tag-csv-error-download"
							onclick={handleDownloadCsvErrorRows}
						>
							エラー行をCSVでダウンロード
						</button>
					</div>
				{/if}

				{#if csvUpdateClassification.updateRows.length === 0}
					<p class="note">変更対象がありません。</p>
				{/if}

				{#if csvUpdateValidationResult}
					{@render csvUpdateBatchRowErrors(csvUpdateValidationResult, csvUpdateChangedRows)}
				{/if}

				{#if csvUpdateValidatedFresh}
					<NewlyWritableNotice newlyWritable={csvUpdateValidationResult?.newlyWritable} />
				{/if}
				<div class="actions">
					<button
						type="button"
						data-testid="tag-csv-update-validate"
						onclick={handleValidateCsvUpdate}
						disabled={csvUpdateClassification.updateRows.length === 0 || isDrawerBusy()}
					>
						検証
					</button>
					<button
						type="button"
						data-testid="tag-csv-update-apply"
						onclick={handleApplyCsvUpdate}
						disabled={!csvUpdateValidatedFresh || isDrawerBusy()}
					>
						更新を適用
					</button>
					{#if csvUpdateClassification.updateRows.length > 0 && !csvUpdateValidatedFresh}
						<span class="hint">
							先に「検証」を実行してください（ファイルを差し替えると再検証が必要）。
						</span>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</Drawer>

<ConfirmDialog
	open={!!writableConfirm}
	title={writableConfirm?.title ?? ''}
	message={writableConfirm?.message ?? ''}
	width="32rem"
	confirmLabel="保存"
	cancelLabel="キャンセル"
	oncancel={() => writableConfirm?.answer(false)}
	onconfirm={() => writableConfirm?.answer(true)}
/>

<!--
	#342 段階B: 式欄のセグメント補完ポップアップ。`position: fixed` で
	キャレット位置に浮かべるため、Drawer/ペインの中ではなく**ページ直下**に
	置く（狭幅の `<Modal>`/`<Drawer>` で式欄を開いているときも同じように
	出る - 補完はキーボードだけで完結しグリッドを使わないので、「一覧から
	挿入」トグルが広幅ペイン限定なのとは違って幅の制約が無い）。
-->
{#if completionVisible}
	<CompletionPopup
		x={completionAnchor.x}
		y={completionAnchor.y}
		lineHeight={completionAnchor.lineHeight}
		candidates={visibleCompletionCandidates}
		totalCount={allCompletionCandidates.length}
		activeIndex={completionActiveIndex}
		onSelect={acceptCompletion}
		onHover={(i) => (completionActiveIndex = i)}
		onClose={dismissCompletion}
		anchorEl={exprTextareaEl}
		onReanchor={reanchorCompletion}
	/>
{/if}

<style>
	.page {
		height: calc(100vh - var(--banto-shell-header-height) - 2.5rem);
		display: flex;
		flex-direction: column;
		min-height: 0;
		gap: 0.75rem;
	}

	.page-header {
		flex: 0 0 auto;
	}

	.page-header h2 {
		margin: 0;
		font-size: 1.1rem;
	}

	.content {
		flex: 1;
		min-height: 0;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		overflow: hidden;
	}

	/*
	 * T19 S1-a: ツリーペイン全体のラッパ。ツリー本体と常設ボタンを縦積みにして
	 * スクロール領域を共有する（別スクロール領域には分けない - ツリーが
	 * 空/短い環境で不要な二重スクロールバーを避けるため）。#1253 から枠
	 * （`ThreePaneDock`）のパネルの高さいっぱいで、スクロールはこの要素が持つ
	 * （常設ボタンの `sticky` の基準。タグモニタの `.tree-pane` と同じ）。
	 */
	.tree-pane {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		overflow: auto;
	}

	/* T19 S1-a: 接続・グループの常設作成ボタン。右ペインの `.toolbar`（タグ用）
	   とは対象が違うため混ぜない - 見た目もツリー直上の帯として区別する。 */
	.tree-toolbar {
		flex: 0 0 auto;
		display: flex;
		gap: 0.5rem;
		padding: 0.6rem 0.75rem;
		border-bottom: 1px solid var(--banto-border);
		position: sticky;
		top: 0;
		background: var(--banto-surface);
		z-index: 1;
	}

	.tree-toolbar button {
		font-size: 0.78rem;
		padding: 0.35rem 0.6rem;
	}

	.right-pane {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		padding: 1rem 1.25rem;
	}

	/* #1253: 枠の操作（ツリー・属性の表示・非表示、選択名、「表示」メニュー）。 */
	.frame-toolbar {
		flex: 0 0 auto;
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin-bottom: 0.6rem;
		min-width: 0;
	}

	.frame-toolbar-spacer {
		flex: 1;
	}

	/* タグモニタの `.tool-button` と同じ見た目。 */
	.tool-button {
		padding: 0.3rem 0.6rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		color: var(--banto-text);
		font: inherit;
		font-size: 0.8rem;
		cursor: pointer;
		white-space: nowrap;
	}

	.tool-button:hover:not(:disabled) {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
	}

	.tool-button[aria-pressed='true'] {
		background: var(--banto-bg);
		border-color: var(--banto-primary);
	}

	.read-only-badge {
		flex: 0 0 auto;
		font-size: 0.75rem;
		color: var(--banto-text-muted);
	}

	/* #1255: 値の列の購読の状態（タグモニタの状態の行と同じ見た目・文言）。 */
	.stream-status {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
		min-width: 0;
		font-size: 0.75rem;
		color: var(--banto-text-muted);
	}

	.stream-status.status-warning {
		color: var(--banto-danger);
	}

	.stream-status-text {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.ws-dot {
		flex: 0 0 auto;
		display: inline-block;
		width: 0.55rem;
		height: 0.55rem;
		border-radius: 50%;
		background: var(--banto-text-muted);
	}

	.ws-dot.on {
		background: var(--banto-primary);
	}

	.ws-dot.off {
		background: var(--banto-danger);
	}

	/* #1255: 現在値・品質の色分け（タグモニタの `.quality-*` と同じ）。 */
	.value-cell.quality-good {
		color: var(--banto-text);
	}

	.value-cell.quality-bad {
		color: var(--banto-danger);
		font-weight: 600;
	}

	.value-cell.quality-stale,
	.value-cell.quality-inactive {
		color: var(--banto-text-muted);
	}

	.value-cell.quality-unverified {
		color: var(--banto-text-muted);
		font-style: italic;
	}

	.sim-badge {
		display: inline-block;
		margin-left: 0.35rem;
		padding: 0.05rem 0.35rem;
		border-radius: var(--banto-radius);
		border: 1px solid var(--banto-warning);
		color: var(--banto-warning);
		font-size: 0.65rem;
		font-weight: 700;
	}

	/* #378: 何で絞られているか（ツリーを閉じていても見える）。 */
	.tree-selection {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.8rem;
		font-weight: 600;
	}

	/* #1253: 右（属性）で編集していないときの案内。 */
	.attribute-empty {
		padding: 1rem 1.25rem;
	}

	/*
	 * #1179 PR3a: 中央のタブ。`Tabs` はタブ列とパネルを並べて描くだけなので、
	 * 表示中のパネルが残りの高さを埋めるようにする（グリッドの高さの基準）。
	 */
	.view-tabs {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-height: 0;
	}

	.view-tabs > :global(.banto-tabs__panel:not([hidden])) {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-height: 0;
	}

	/* 「すべて」はタブ列を出さない（`hideSingleTab`）ので、パネルの上の余白を詰める。 */
	.view-tabs.single > :global(.banto-tabs__panel) {
		padding-block-start: 0;
	}

	/*
	 * #1199: 低い画面ではツールバーの折り返しで一覧の高さが無くなるので、一覧には最小の高さ
	 * （`.grid-wrap`）を持たせ、入りきらないときはこのペインが縦にスクロールする。
	 * 高さが足りるときはスクロールしない。
	 */
	.list-pane {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-height: 0;
		gap: 0.6rem;
		overflow: auto;
	}

	.settings-pane {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		overflow: auto;
		max-width: 48rem;
	}

	.settings-title {
		margin: 0;
		font-size: 1rem;
	}

	.settings-groups {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.5rem;
		border-top: 1px solid var(--banto-border);
		padding-top: 0.75rem;
	}

	.settings-groups h4 {
		margin: 0;
		font-size: 0.9rem;
	}

	.settings-group-list {
		margin: 0;
		padding: 0;
		list-style: none;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.settings-group-list li {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
	}

	.link-button {
		padding: 0;
		border: none;
		background: none;
		color: var(--banto-primary);
		text-decoration: underline;
		cursor: pointer;
		font: inherit;
	}

	/*
	 * #375: 非モーダルの編集ペイン。幅・境界線・リサイズは枠
	 * （#1253 から `ThreePaneDock` の右 = 属性）が持つ。Drawer と違い
	 * `position: fixed` でもオーバーレイでもないため、左ツリーと中央グリッドは
	 * そのままクリックできる。見た目だけは Drawer のパネルに揃える（ヘッダー帯・
	 * 本文の独立スクロール）。
	 */
	.edit-pane {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		background: var(--banto-surface-raised, var(--banto-surface));
	}

	.edit-pane-header {
		flex: 0 0 auto;
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 1rem 1.25rem;
		border-bottom: 1px solid var(--banto-border);
	}

	.edit-pane-header h3 {
		margin: 0;
		font-size: 1rem;
	}

	.edit-pane-close {
		border: none;
		background: none;
		color: var(--banto-text-muted);
		font-size: 1.25rem;
		line-height: 1;
		padding: 0.15rem 0.4rem;
		cursor: pointer;
		border-radius: var(--banto-radius);
	}

	.edit-pane-close:hover {
		color: var(--banto-text);
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
	}

	.edit-pane-body {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		padding: 1rem 1.25rem 1.5rem;
	}

	.toolbar {
		flex: 0 0 auto;
		display: flex;
		align-items: center;
		gap: 0.6rem;
		flex-wrap: wrap;
	}

	/* T18-3d: CSVエクスポートの出力範囲セレクタ（ツールバー内、既存の
		`.field select` は Drawer 内専用のため流用せずここで最小定義する）。 */
	.csv-export-scope {
		padding: 0.4rem 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
		font-size: 0.8rem;
		font-family: inherit;
	}

	.search-box {
		margin-left: auto;
		min-width: 220px;
		padding: 0.4rem 0.6rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
		font-size: 0.8rem;
		font-family: inherit;
	}

	.count {
		flex: 0 0 auto;
		color: var(--banto-text-muted);
		font-size: 0.75rem;
	}

	.note {
		flex: 0 0 auto;
		margin: 0;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}

	/*
	 * T19 S1-c（UX-33）: ツールバーの登録先表示（対象グループが決まっている
	 * とき）。ボタンと並ぶので `.note` より主張を強くする - ミュートせず
	 * 通常のテキスト色・太字にして「今どこへ登録するか」を目立たせる。
	 */
	.registration-target {
		flex: 0 0 auto;
		font-weight: 600;
		font-size: 0.85rem;
	}

	/* 対象グループ未選択時の案内。ボタンが消えるだけにならないよう
	   `.note` と同じ控えめな見た目でその場に文言を残す。 */
	.registration-hint {
		flex: 0 0 auto;
		color: var(--banto-text-muted);
		font-size: 0.85rem;
	}

	.loading {
		color: var(--banto-text-muted);
	}

	/* T18-1（TAG-UX-C 6点目）: 初期読込失敗（一覧なし）時のエラー文言 + 再試行ボタン。 */
	.empty-state {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.5rem;
	}

	/*
		T18-2d（TAG-UX-A）: 前工程への移動リンク・作成直後の「次へ」導線バナー。
		T19 S1-d（UX-30、2026-09-03）: 前工程への移動は `<a href>` から
		「その場で Drawer を開く」`<button>` へ差し替えたため、`<a>`/`<button>`
		どちらに付けても同じ見た目になるよう境界線・フォント・カーソルを
		明示的にリセットする（`<a>`（確認導線バナー、T18-4c）は無改変）。
	*/
	.onboarding-cta {
		display: inline-block;
		padding: 0.3rem 0.75rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font: inherit;
		font-weight: 600;
		font-size: 0.8rem;
		text-decoration: none;
		white-space: nowrap;
		cursor: pointer;
	}

	.onboarding-cta:hover {
		background: var(--banto-primary-hover);
	}

	.onboarding-banner {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.75rem;
		margin-bottom: 0.75rem;
		padding: 0.5rem 0.8rem;
		border: 1px solid var(--banto-primary);
		border-radius: var(--banto-radius);
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
		font-size: 0.85rem;
	}

	/* 再読込失敗だが stale 一覧が残っている場合の、一覧上部のエラーバナー。 */
	.reload-banner {
		flex: 0 0 auto;
		display: flex;
		align-items: center;
		gap: 0.6rem;
		flex-wrap: wrap;
	}

	/*
	 * #1199: 一覧の最小の高さ = 列の見出し + 4 行。ペインがそれより低いときはペインの高さに
	 * 留める（見出しと行が同時に見え、キーボードで行を移っても表示の外へ出ない）。
	 * 横のスクロールバーの分は足さない: 1024×768 は今の高さで 4 行が見えていて、足すと
	 * ペインに縦のスクロールバーが出て幅が減り、ツールバーがもう 1 段折り返して行が減る。
	 * `overflow: hidden`: グリッドは高さ 100% の下に読み上げ用の 1px の要素（絶対配置）を置くので、
	 * 切らないと上の `.list-pane` に 1px のスクロールバーが出る。列のメニューなどはグリッドの
	 * スクロール領域の中なので、ここで切っても変わらない。
	 */
	.grid-wrap {
		flex: 1;
		overflow: hidden;
		min-height: min(calc(var(--banto-grid-header-height) + 4 * var(--banto-grid-row-height)), 100%);
	}

	.drawer-section {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.form-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
		gap: 0.75rem;
		margin-bottom: 0.75rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		font-size: 0.8rem;
		color: var(--banto-text-muted);
	}

	.field.checkbox {
		flex-direction: row;
		align-items: center;
		gap: 0.4rem;
	}

	.field.wide {
		grid-column: 1 / -1;
	}

	/* T19 S1-b（UX-36）: 連続登録フォームの詳細セクション2つを form-grid 内で全幅にする。 */
	.continuous-detail-wrap {
		grid-column: 1 / -1;
	}

	/* T20 ②a: 構造体登録のフィールド行一覧。連続登録の form-grid とは別に、
	   1行=1フィールドの横並びグリッドとして独立させてある（フィールド数が
	   可変で、行の追加/削除ボタンを行末に持つため）。 */
	.struct-fields {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		margin-bottom: 0.75rem;
	}

	.struct-field-row {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0.5rem;
		padding: 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}

	.struct-field-row .field {
		min-width: 8rem;
	}

	.struct-collisions {
		margin: 0.5rem 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--banto-danger);
		border-radius: var(--banto-radius);
	}

	.struct-collisions ul {
		margin: 0.25rem 0 0;
		padding-left: 1.25rem;
		font-size: 0.75rem;
	}

	.struct-row-collision {
		background: color-mix(in srgb, var(--banto-danger) 12%, transparent);
	}

	.field input,
	.field select,
	.field textarea {
		padding: 0.4rem 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
		font-family: inherit;
	}

	.field textarea {
		resize: vertical;
	}

	/*
	 * #342 段階A: 式欄のエラー位置インライン表示（`#tag-expression` の
	 * doc comment参照）。`.expr-mirror` は textarea と全く同じ box model
	 * （padding/border/font）で重ね、下線を付けたい1文字だけ見える色を
	 * 持たせる（それ以外は `color: transparent`）。textarea 側の背景を
	 * 透明にすることでミラーの下線がその下から透ける - 背景色そのものは
	 * `.expr-field-wrap` へ移した（`.field input, .field select, .field
	 * textarea` の既定背景と視覚的に同じにするため、同じ変数を使う）。
	 */
	.expr-field-wrap {
		position: relative;
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
	}

	.expr-field-wrap .expr-mirror {
		position: absolute;
		inset: 0;
		margin: 0;
		padding: 0.4rem 0.5rem;
		border: 1px solid transparent;
		border-radius: var(--banto-radius);
		font-family: inherit;
		font-size: inherit;
		line-height: inherit;
		white-space: pre-wrap;
		overflow-wrap: break-word;
		overflow: hidden;
		color: transparent;
		pointer-events: none;
	}

	.expr-field-wrap .expr-error-char {
		color: transparent;
		border-bottom: 2px solid var(--banto-danger);
		background: color-mix(in srgb, var(--banto-danger) 18%, transparent);
	}

	.expr-field-wrap textarea#tag-expression {
		position: relative;
		background: transparent;
	}

	/* エラーメッセージをクリック可能にする（エラー位置へキャレット移動、`errPos` 宣言のコメント参照）。 */
	.expr-error-jump {
		display: block;
		background: none;
		border: none;
		padding: 0;
		margin: 0;
		font: inherit;
		text-align: left;
		text-decoration: underline;
		cursor: pointer;
	}

	.expr-error-jump:disabled {
		text-decoration: none;
		cursor: default;
	}

	/*
	 * #342 段階C: 「一覧から挿入」トグル（式欄の直下）。ボタンと説明文を
	 * 1行に並べるだけで、ON/OFF の見た目は `aria-pressed` に対する
	 * `[aria-pressed='true']` で出す（新しい状態クラスを増やさない）。
	 */
	.expr-insert-row {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		flex-wrap: wrap;
		margin-top: 0.35rem;
	}

	.expr-insert-toggle {
		flex: none;
		padding: 0.2rem 0.5rem;
		font-size: 0.75rem;
	}

	.expr-insert-toggle[aria-pressed='true'] {
		/* `.tag-row-selected` と同じ「primary の薄い塗り + primary の枠」で、
		   文字色はテーマ既定のまま（`--banto-on-primary` は theme に無い）。 */
		background: color-mix(in srgb, var(--banto-primary) 18%, transparent);
		border-color: var(--banto-primary);
	}

	.expr-preview {
		margin-top: 0.35rem;
		padding: 0.5rem 0.6rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
	}

	.expr-preview .note {
		margin: 0.15rem 0;
	}

	.expr-refs {
		margin: 0.15rem 0;
		padding-left: 1.25rem;
		font-size: 0.75rem;
	}

	.field.checkbox input {
		width: auto;
	}

	.hint {
		font-size: 0.7rem;
		color: var(--banto-text-muted);
	}

	/* R2b-6d-2b: ドライバの addressHelp は複数行。改行を保って表示する。 */
	.hint.driver-help {
		white-space: pre-line;
	}

	/*
	 * form-grid の全幅で表示する。`.warn` と同じ「独立して grid-column を持つ」流儀
	 * （`.wide` 単体クラスは `.field.wide` にしか効かないため）。
	 */
	.hint.wide {
		grid-column: 1 / -1;
		margin: 0;
	}

	.required {
		margin-left: 0.15rem;
		color: var(--banto-danger);
	}

	.err {
		color: var(--banto-danger);
		font-size: 0.75rem;
	}

	/*
	 * T18-2b（TAG-UX-6「入力中に共通 preflight を実行する」）: アドレス欄の
	 * デバウンス dry-run 検証の参考表示。送信時の `.err`（固定でエラー色）
	 * と違い、確認中/OK/エラーの3状態を持つのでそれぞれ控えめな色分けに
	 * する。
	 */
	.address-preflight-checking {
		color: var(--banto-text-muted);
	}

	.address-preflight-ok {
		color: var(--banto-success, #1a7f37);
	}

	.address-preflight-error {
		color: var(--banto-danger);
	}

	/*
	 * T18-2a（TAG-UX-B「常用する基本設定と、詳細設定を fieldset /
	 * 折りたたみで分ける」）: 表示・スケーリング／書き込み安全
	 * 設定の2つの `<details>`（「しきい値」は #533 で外した）。基本 form-grid と視覚的に区切るため上に
	 * 罫線を引く。
	 */
	.detail-group {
		border-top: 1px solid var(--banto-border);
		padding-top: 0.6rem;
		margin-top: 0.1rem;
	}

	.detail-group summary {
		cursor: pointer;
		padding: 0.3rem 0;
		font-size: 0.85rem;
		font-weight: 600;
		color: var(--banto-text);
	}

	.detail-group[open] summary {
		margin-bottom: 0.3rem;
	}

	/*
	 * T19 S1-b（UX-36「値が設定されているときは、閉じていてもそれが分かる
	 * ようにする」）: 詳細セクションが閉じたままでも視認できるバッジ。
	 * 色は warning ではなく primary 系（危険ではなく「情報あり」の意味）。
	 */
	.detail-value-badge {
		display: inline-block;
		margin-left: 0.5rem;
		padding: 0.05rem 0.5rem;
		border-radius: 999px;
		font-size: 0.7rem;
		font-weight: 600;
		color: var(--banto-primary);
		background: color-mix(in srgb, var(--banto-primary) 14%, transparent);
		vertical-align: middle;
	}

	/*
	 * S3（docs/hub/banto-hub-external-db-design.md §7 row S3）: db タグ種別の
	 * 読み取り専用バッジ（`<select>` の代わり）。`.detail-value-badge` と
	 * 同じ「primary 系の丸バッジ」の見た目を流用する。
	 */
	.db-tag-kind-badge {
		display: inline-block;
		padding: 0.3rem 0.6rem;
		border-radius: var(--banto-radius);
		font-size: 0.85rem;
		font-weight: 600;
		color: var(--banto-primary);
		background: color-mix(in srgb, var(--banto-primary) 14%, transparent);
		width: fit-content;
	}

	/* S3: 「列を取得」で提示する結果列名候補。 */
	.db-column-candidates {
		margin-top: 0.4rem;
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
	}

	.db-column-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 0.35rem;
	}

	.db-column-candidate {
		font-size: 0.75rem;
		padding: 0.2rem 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
	}

	button.db-column-candidate {
		cursor: pointer;
	}

	button.db-column-candidate[aria-pressed='true'] {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
		border-color: var(--banto-primary);
	}

	/*
	 * 未対応列（v1 が扱えない pgType）はグレーアウトし、クリックできない
	 * ことを見た目でも示す（実装指示4「unsupported columns shown greyed」）。
	 */
	.db-column-candidate-unsupported {
		color: var(--banto-text-muted);
		background: transparent;
		font-style: italic;
	}

	/* T18-2a（TAG-UX-B「書き込み許可…ON 時に安全上の影響を説明する」）。 */
	.warn {
		grid-column: 1 / -1;
		margin: 0;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--banto-warning);
		border-radius: var(--banto-radius);
		background: color-mix(in srgb, var(--banto-warning) 12%, transparent);
		color: var(--banto-text);
		font-size: 0.78rem;
	}

	/*
	 * T18-2a（TAG-UX-B「保存前に…固定領域で確認できるようにする」）: 保存
	 * 前の確認領域。フォームの他部分と視覚的に区別できるよう枠付きの箱に
	 * する。
	 */
	.confirm-panel {
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface-raised);
		padding: 0.75rem;
		margin-bottom: 0.75rem;
	}

	.confirm-title {
		margin: 0 0 0.5rem;
		font-size: 0.8rem;
		font-weight: 600;
		color: var(--banto-text);
	}

	/*
	 * T19 S2-c1（UX-37）: 一括削除の確認文言
	 * （`formatTagsBulkDeleteConfirmMessage`）は改行区切りの複数行文字列
	 * なので、`.note`（既定 `white-space: normal`）のままだと改行が潰れる。
	 */
	.bulk-delete-message {
		white-space: pre-line;
	}

	.confirm-list {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		margin: 0;
	}

	.confirm-row {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
	}

	.confirm-row dt {
		flex: 0 0 auto;
		min-width: 6.5rem;
		color: var(--banto-text-muted);
		font-size: 0.72rem;
	}

	.confirm-row dd {
		margin: 0;
		color: var(--banto-text);
		font-size: 0.8rem;
		font-weight: 600;
		word-break: break-all;
	}

	.actions {
		display: flex;
		gap: 0.75rem;
	}

	button {
		padding: 0.5rem 1rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font-weight: 600;
		cursor: pointer;
	}

	button:hover:not(:disabled) {
		background: var(--banto-primary-hover);
	}

	button:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	button.danger {
		background: transparent;
		border: 1px solid var(--banto-danger);
		color: var(--banto-danger);
	}

	button.danger:hover {
		background: color-mix(in srgb, var(--banto-danger) 10%, transparent);
	}

	button.secondary {
		background: transparent;
		border: 1px solid var(--banto-border);
		color: var(--banto-text-muted);
	}

	button.secondary:hover:not(:disabled) {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
		color: var(--banto-text);
	}

	h4 {
		margin: 0.75rem 0 0.5rem;
		font-size: 0.85rem;
	}

	.preview-wrap {
		max-height: 260px;
		overflow: auto;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}

	/* T18-3d: CSV インポートモード切替（新規追加/既存更新）のラジオ行。 */
	.csv-mode-field {
		flex-direction: row;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.75rem;
	}

	.csv-mode-label {
		font-weight: 600;
	}

	.csv-mode-options {
		display: flex;
		gap: 1rem;
	}

	.csv-mode-options label {
		display: flex;
		align-items: center;
		gap: 0.3rem;
		font-weight: normal;
		color: var(--banto-text);
	}

	.csv-mode-options input {
		width: auto;
	}

	.preview-table,
	.error-table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.8rem;
	}

	.preview-table th,
	.preview-table td,
	.error-table th,
	.error-table td {
		padding: 0.35rem 0.6rem;
		border-bottom: 1px solid var(--banto-border);
		text-align: left;
	}

	.error-table {
		margin-top: 0.5rem;
	}

	.error-table th,
	.error-table td {
		color: var(--banto-danger);
	}

	/* T18-1（TAG-UX-C 4点目「差分表示 UI」）: revision 競合時にフォーム上部へ出す差分パネル。 */
	.conflict-panel {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.75rem;
		border: 1px solid var(--banto-danger);
		border-radius: var(--banto-radius);
	}

	.conflict-title {
		margin: 0;
		font-size: 0.85rem;
		font-weight: 600;
		color: var(--banto-danger);
	}

	/*
	 * T18-3b（一括操作）: 選択モード中に選択済みの行を一覧で一目で分かる
	 * よう強調する。plc-connections ページの `.sim-row`（spec M14 の
	 * rowClass 仕組み）と同じパターン - BantoGrid 内部の DOM はこの
	 * コンポーネントのスコープド CSS の外なので :global が必要。
	 */
	:global(.row.tag-row-selected) {
		background: color-mix(in srgb, var(--banto-primary) 14%, transparent);
		border-left: 3px solid var(--banto-primary);
	}

	/*
	 * #1255 段階 ③（タグモニタから移した）: `?focus=` の確認対象の持続的な強調
	 * （`.tag-row-selected` と同じ配色）と、値・品質が変わった直後の一瞬の強調
	 * （`value-flash`。数百 ms で外れる）。同時に付いても両立する。
	 */
	:global(.row.confirm-target) {
		background: color-mix(in srgb, var(--banto-primary) 14%, transparent);
		border-left: 3px solid var(--banto-primary);
	}

	:global(.row.value-flash) {
		background: color-mix(in srgb, var(--banto-primary) 22%, transparent);
		transition: background 0.6s ease-out;
	}

	/*
	 * #342 段階C: 「一覧から挿入」が ON の間、挿入できない行（自タグ・
	 * 式で表せない名前・文字列型・循環になる参照の4種類）を淡色にする
	 * （`blockedInsertTargets` の判定と同じ）。`.tag-row-selected` と同じ
	 * rowClass 仕組み（`:global` が要る理由もそちらのコメント参照）。
	 * 色だけに頼らず、クリックすれば理由のトーストも出る。
	 */
	:global(.row.tag-row-insert-blocked) {
		opacity: 0.45;
	}

	/* #342 段階C: 「一覧から挿入」ON のときだけ出るグリッド側の状態表示。 */
	.insert-armed-badge {
		color: var(--banto-primary);
		font-weight: 600;
	}
</style>
