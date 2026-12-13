# no-diag
# An unknown package has no complete export inventory, so missing names stay silent.
box::use(unknownpkg[filtr])
box::use(unknownpkg)
unknownpkg$filtr()
