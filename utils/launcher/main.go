package main

import "os/exec"

func main() {
	exec.Command("rundll32", "url.dll,FileProtocolHandler",
		"http://127.0.0.1:58000/local").Start()
}
