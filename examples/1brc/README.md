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
| 100 million, already in memory | 1.8 to 2.0 s | 41 MB |
| 1 billion, from a slow USB drive | 433 s, of which 67 s of work spread over the cores | 40 MB |

Measured on an 8-core M1 with 8 GB and 413 made-up stations; the file repeats the
same 10 million rows. The billion rows (18 GB) don't fit in this machine's memory,
and the drive gives 42 MB a second: only reading the file takes as long.

A plain Go program, run in turns with this one on 100 million rows, took 1.6 to
1.8 s where this one took 2.4 to 3.1 s (the machine was busier than above). The
Go program read the same rows as 100 separate files.
