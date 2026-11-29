import { StateEffect, StateField, type Range } from "@codemirror/state";
import { Decoration, type DecorationSet, EditorView } from "@codemirror/view";

export const setAddedLines = StateEffect.define<readonly number[]>();

const lineDecoration = Decoration.line({
  attributes: {
    class: "cm-added-line",
    "data-added-line": "true",
  },
});

export const addedLinesField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    let next = value.map(tr.changes);
    for (const effect of tr.effects) {
      if (effect.is(setAddedLines)) {
        const ranges: Range<Decoration>[] = [];
        for (const number of effect.value) {
          if (number >= 1 && number <= tr.state.doc.lines) {
            const line = tr.state.doc.line(number);
            ranges.push(lineDecoration.range(line.from));
          }
        }
        next = Decoration.set(ranges, true);
      }
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});
