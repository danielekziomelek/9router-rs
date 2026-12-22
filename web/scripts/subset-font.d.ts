// subset-font ships no types, and @types/subset-font (2.3.0, for subset-font
// 2.3) predates keepAllGlyphs and requires `text: string`, which the
// keepAllGlyphs call in vendor-fonts.ts must not pass. This declaration
// mirrors the options subset-font 2.10 actually reads (its index.js/README).
declare module 'subset-font' {
  interface SubsetFontOptions {
    targetFormat?: 'sfnt' | 'woff' | 'woff2' | 'truetype'
    preserveNameIds?: number[]
    keepFeatures?: string[]
    variationAxes?: Record<string, number | { min: number; max: number; default?: number }>
    noLayoutClosure?: boolean
    glyphNames?: boolean
    noHinting?: boolean
    notdefOutline?: boolean
    dropTables?: string[]
    keepAllGlyphs?: boolean
  }

  function subsetFont(
    buffer: Buffer,
    text: string | null | undefined,
    options?: SubsetFontOptions
  ): Promise<Buffer>

  export default subsetFont
}
