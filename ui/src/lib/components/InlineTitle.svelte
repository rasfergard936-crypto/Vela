<script lang="ts">
  interface Props {
    title: string;
    editable?: boolean;
    onCommit: (nextTitle: string) => Promise<void>;
  }

  let { title, editable = true, onCommit }: Props = $props();

  let editing = $state(false);
  let saving = $state(false);
  let draft = $state('');
  let inlineError = $state<string | null>(null);
  let inputEl = $state<HTMLInputElement | null>(null);

  function startEdit() {
    if (!editable || saving) return;
    draft = title;
    inlineError = null;
    editing = true;
    queueMicrotask(() => {
      inputEl?.focus();
      inputEl?.select();
    });
  }

  function cancelEdit() {
    editing = false;
    inlineError = null;
  }

  async function commitEdit() {
    if (!editing || saving) return;
    const trimmed = draft.trim();
    if (!trimmed) {
      inlineError = 'Dosya adı boş olamaz.';
      return;
    }
    if (trimmed === title) {
      editing = false;
      inlineError = null;
      return;
    }
    saving = true;
    inlineError = null;
    try {
      await onCommit(trimmed);
      editing = false;
    } catch (err) {
      inlineError = String(err);
    } finally {
      saving = false;
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      void commitEdit();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      cancelEdit();
    }
  }
</script>

<div class="title-wrap" class:editing>
  {#if editing}
    <input
      bind:this={inputEl}
      class="title-input"
      type="text"
      bind:value={draft}
      disabled={saving}
      onkeydown={handleKeydown}
      onblur={() => void commitEdit()}
      aria-label="Dosya adını düzenle"
    />
  {:else if editable}
    <button
      type="button"
      class="title-btn"
      title="Dosya adını düzenlemek için tıklayın"
      onclick={startEdit}
    >
      <span class="title-text">{title}</span>
      <span class="edit-hint" aria-hidden="true">✎</span>
    </button>
  {:else}
    <span class="title-static">{title}</span>
  {/if}

  {#if inlineError}
    <span class="title-err">{inlineError}</span>
  {/if}
</div>

<style>
  .title-wrap {
    min-width: 0;
    max-width: 100%;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 3px;
  }

  .title-wrap.editing {
    flex: 1 1 auto;
    align-items: stretch;
  }

  .title-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    max-width: 100%;
    padding: 2px 5px;
    margin: 0;
    border-radius: 5px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-primary);
    font-size: 13.5px;
    font-weight: 600;
    text-align: left;
  }

  .title-btn:hover {
    background: var(--bg-drawer);
    border-color: var(--border-subtle);
  }

  .title-text,
  .title-static {
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .title-static {
    max-width: 100%;
    font-size: 13.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .edit-hint {
    opacity: 0;
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
    transition: opacity 120ms ease;
  }

  .title-btn:hover .edit-hint {
    opacity: 1;
  }

  .title-input {
    width: 100%;
    background: var(--bg-input);
    color: var(--text-primary);
    border: 1px solid var(--accent);
    border-radius: 6px;
    padding: 3px 8px;
    font-size: 13px;
    font-weight: 600;
    outline: none;
  }

  .title-err {
    font-size: 11.5px;
    color: var(--danger-text);
  }
</style>
