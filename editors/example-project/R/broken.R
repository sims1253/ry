# Purpose: a deliberate RY000 syntax-error region. The valid statements
# around it matter: they keep the file above the not-r-source heuristic
# (RY097) so the parse errors surface as RY000 instead of suppressing the
# whole file. Semantic findings are suppressed on files with syntax errors
# so later recovered statements do not produce unreliable diagnostics.
#
# Expected diagnostics: four RY000 spans inside brew_ratio().

oz_per_cup <- 8
beans_per_shot <- 18
grinds_per_day <- oz_per_cup * 3
shots_per_day <- grinds_per_day / beans_per_shot

brew_ratio <- function(dose {
  dose +
}

daily_shots <- shots_per_day + 1
weekly <- daily_shots * 7L
