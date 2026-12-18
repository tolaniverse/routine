package main

import (
	"fmt"
	"os"
	"runtime"
	"sync"
	"time"
)

func tree(n int) int {
	if n <= 1 {
		return 1
	}
	var a, b int
	var wg sync.WaitGroup
	wg.Add(2)
	go func() { a = tree(n / 2); wg.Done() }()
	go func() { b = tree(n - n/2); wg.Done() }()
	wg.Wait()
	return a + b
}

func main() {
	if os.Args[1] == "tree" {
		t := time.Now()
		fmt.Println(tree(1000000), time.Since(t))
		return
	}
	n := 1000000
	ch := make(chan int)
	var wg sync.WaitGroup
	wg.Add(n)
	for i := 0; i < n; i++ {
		go func() { <-ch; wg.Done() }()
	}
	time.Sleep(time.Second)
	var m runtime.MemStats
	runtime.ReadMemStats(&m)
	fmt.Printf("%d goroutines parked: %d MB from the system\n", n, m.Sys>>20)
	close(ch)
	wg.Wait()
}
