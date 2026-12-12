# Stack profile

`OTL::Coverage::SearchFmt2Binary(unsigned short) const` (`CoreText`) accounts for **11.48%** of the current self weight (76000000 of 662000000 ns).
The top 5 leaves account for **36.40%**.

## Selection

- **Profile** · `Instruments` · track 2 · `[0..720999543)` ns · 662 observations · 0 marks · **662000000 ns**

Time is statistical sample weight. A system call can include waiting. Check callers before estimating what work you can avoid.
Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.

## Hot spots

| # | Function | Self (ns) | Self share | Inclusive (ns) | Inclusive share |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | `OTL::Coverage::SearchFmt2Binary(unsigned short) const` (`CoreText`) | 76000000 | 11.48% | 76000000 | 11.48% |
| 2 | `TRunGlue::FocusOnIndex(long) const` (`CoreText`) | 52000000 | 7.85% | 52000000 | 7.85% |
| 3 | `OTL::ClassDefTable::ClassOf(unsigned short) const` (`CoreText`) | 39000000 | 5.89% | 39000000 | 5.89% |
| 4 | `ItemVariationStore::RegionAxisCoordinates::ComputeScalar(short) const` (`CoreText`) | 38000000 | 5.74% | 38000000 | 5.74% |
| 5 | `TRunGlue::GetGlyphID(long) const` (`CoreText`) | 36000000 | 5.44% | 54000000 | 8.16% |
| 6 | `TGlyphIterator::CurrentGlyphIsIgnored(OTL::Lookup const*) const` (`CoreText`) | 33000000 | 4.98% | 73000000 | 11.03% |
| 7 | `TOpenTypePositioningEngine::PositionRuns(SyncState&, KerningStatus&)` (`CoreText`) | 31000000 | 4.68% | 298000000 | 45.02% |
| 8 | `ItemVariationStore::ValueForDeltaSet(unsigned short, unsigned short, std::__1::variant<std::__1::span<short const, 18446744073709551615ul>, std::__1::span<double const, 18446744073709551615ul>>) const` (`CoreText`) | 19000000 | 2.87% | 63000000 | 9.52% |
| 9 | `PairSet::ValuePair(unsigned short, unsigned short, unsigned short, void const*) const` (`CoreText`) | 19000000 | 2.87% | 19000000 | 2.87% |
| 10 | `OTL::Coverage::SearchFmt1Binary(unsigned short) const` (`CoreText`) | 18000000 | 2.72% | 18000000 | 2.72% |

### Heaviest paths to the top leaves

1. **76000000 of 76000000 ns** · (15 earlier calls) → `TTypesetterAttrString::Initialize(__CFAttributedString const*, bool)` → `TTypesetter::FinishLayout(std::__1::tuple<TLine const*, TCharStream const*, void const* (*)(__CTRun const*, __CFString const*, void*), void*, std::__1::shared_ptr<TBidiLevelsProvider>*, unsigned int, unsigned char, bool, long*> const&, TRunGlue&, signed char, SyncState)` → `TKerningEngine::PositionGlyphs(TRunGlue&, TCharStream const&, signed char)` → `OTL::Coverage::SearchFmt2Binary(unsigned short) const`
2. **7000000 of 52000000 ns** · (18 earlier calls) → `TOpenTypePositioningEngine::PositionRuns(SyncState&, KerningStatus&)` → `TGlyphIterator::NextCoveredBy(OTL::Lookup const&)` → `TGlyphIterator::CurrentGlyphIsIgnored(OTL::Lookup const*) const` → `TRunGlue::FocusOnIndex(long) const`
3. **37000000 of 39000000 ns** · (16 earlier calls) → `TTypesetter::FinishLayout(std::__1::tuple<TLine const*, TCharStream const*, void const* (*)(__CTRun const*, __CFString const*, void*), void*, std::__1::shared_ptr<TBidiLevelsProvider>*, unsigned int, unsigned char, bool, long*> const&, TRunGlue&, signed char, SyncState)` → `TKerningEngine::PositionGlyphs(TRunGlue&, TCharStream const&, signed char)` → `TOpenTypePositioningEngine::PositionRuns(SyncState&, KerningStatus&)` → `OTL::ClassDefTable::ClassOf(unsigned short) const`
4. **38000000 of 38000000 ns** · (20 earlier calls) → `ValueRecord::operator()(TRunGlue::TGlyph)` → `OTL::GDEF::DeltaValue(void const*, void const*, unsigned short, std::__1::span<short const, 18446744073709551615ul>) const` → `ItemVariationStore::ValueForDeltaSet(unsigned short, unsigned short, std::__1::variant<std::__1::span<short const, 18446744073709551615ul>, std::__1::span<double const, 18446744073709551615ul>>) const` → `ItemVariationStore::RegionAxisCoordinates::ComputeScalar(short) const`
5. **8000000 of 36000000 ns** · (15 earlier calls) → `TTypesetterAttrString::Initialize(__CFAttributedString const*, bool)` → `TTypesetter::FinishLayout(std::__1::tuple<TLine const*, TCharStream const*, void const* (*)(__CTRun const*, __CFString const*, void*), void*, std::__1::shared_ptr<TBidiLevelsProvider>*, unsigned int, unsigned char, bool, long*> const&, TRunGlue&, signed char, SyncState)` → `TKerningEngine::PositionGlyphs(TRunGlue&, TCharStream const&, signed char)` → `TRunGlue::GetGlyphID(long) const`

Import note · `Time Profiler assigns a statistical weight to each point sample.`

Import note · `Samples without a backtrace appear as [no stack] (6).`

[![Hot spots in the stack inspector](profile.png)](profile.png)

Review labels, notes and screenshots for sensitive information before sharing.
