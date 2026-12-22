# Our changes to the imported Oscairn sources

`tools/import-oscairn.sh` applies every `*.patch` here, in name order, after copying
Oscairn's files into `third_party/oscairn/`. Name them `NNNN-what.patch`. Each is a change
we need that Oscairn doesn't have: keep it small, and say why in its header, so it can be
offered upstream as it is.
