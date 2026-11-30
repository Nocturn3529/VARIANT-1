export const DECK_BREAKPOINT = {
  narrow: 830,
  medium: 980,
  wide: 1180,
} as const;

export type DeckBreakpoint = typeof DECK_BREAKPOINT[keyof typeof DECK_BREAKPOINT];
