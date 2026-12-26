/**
 * Enables pointer-driven resizing between the left editor pane and right PDF viewer pane.
 * Double-click resets the split ratio to 50/50.
 */
export function attachSplitPane(
  workspace: HTMLElement,
  leftPane: HTMLElement,
  divider: HTMLElement,
): () => void {
  let dragging = false;

  const setRatio = (ratio: number) => {
    const clamped = Math.max(0.25, Math.min(0.75, ratio));
    leftPane.style.flexBasis = `${(clamped * 100).toFixed(2)}%`;
  };

  const onPointerDown = (event: PointerEvent) => {
    dragging = true;
    divider.classList.add('dragging');
    divider.setPointerCapture(event.pointerId);
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';
  };

  const onPointerMove = (event: PointerEvent) => {
    if (!dragging) {
      return;
    }
    const rect = workspace.getBoundingClientRect();
    if (rect.width <= 0) {
      return;
    }
    setRatio((event.clientX - rect.left) / rect.width);
  };

  const onPointerUp = (event: PointerEvent) => {
    if (!dragging) {
      return;
    }
    dragging = false;
    divider.classList.remove('dragging');
    if (divider.hasPointerCapture(event.pointerId)) {
      divider.releasePointerCapture(event.pointerId);
    }
    document.body.style.cursor = '';
    document.body.style.userSelect = '';
  };

  const onDoubleClick = () => {
    setRatio(0.46);
  };

  divider.addEventListener('pointerdown', onPointerDown);
  divider.addEventListener('pointermove', onPointerMove);
  divider.addEventListener('pointerup', onPointerUp);
  divider.addEventListener('pointercancel', onPointerUp);
  divider.addEventListener('dblclick', onDoubleClick);

  return () => {
    divider.removeEventListener('pointerdown', onPointerDown);
    divider.removeEventListener('pointermove', onPointerMove);
    divider.removeEventListener('pointerup', onPointerUp);
    divider.removeEventListener('pointercancel', onPointerUp);
    divider.removeEventListener('dblclick', onDoubleClick);
  };
}
