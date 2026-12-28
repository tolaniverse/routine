# One billion rows

The [one billion row challenge](https://github.com/gunnarmorling/1brc) in
Routine: read `station;temperature` lines and print the lowest, mean and highest
temperature of every station.

```
routine run examples/1brc/main.rn measurements.txt
```

The challenge's repository has a program that makes `measurements.txt`.

Eight subroutines take 4 MB parts of the file from an inbox. Each keeps its own
map, and `main` joins the maps at the end. The file is never in memory as a whole.

| Rows | Time | Most memory |
|---|---|---|
| 10 million | 0.3 s | 270 MB |
| 100 million | 2.8 s | 320 MB |

Measured on an 8-core M1 with 8 GB, 413 stations, and the file already in the
system's cache. The full billion hasn't been run yet. Most of the time goes to
the maps: `set` adds an entry for every row.
