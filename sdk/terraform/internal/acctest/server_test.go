package acctest

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

// sleeper is a child process to stand in for Corrosion or meshuptime. exited is closed once
// it has gone.
func sleeper(t *testing.T) (cmd *exec.Cmd, exited chan struct{}) {
	t.Helper()
	cmd = exec.Command("sleep", "60")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	exited = make(chan struct{})
	go func() { _ = cmd.Wait(); close(exited) }()
	t.Cleanup(func() { _ = cmd.Process.Kill(); <-exited })
	return cmd, exited
}

// deadPID is the pid of a process that has exited.
func deadPID(t *testing.T) int {
	t.Helper()
	cmd := exec.Command("true")
	if err := cmd.Run(); err != nil {
		t.Fatal(err)
	}
	return cmd.Process.Pid
}

func gone(path string) bool {
	_, err := os.Stat(path)
	return os.IsNotExist(err)
}

func exitedWithin(ch chan struct{}, d time.Duration) bool {
	select {
	case <-ch:
		return true
	default:
	}
	select {
	case <-ch:
		return true
	case <-time.After(d):
		return false
	}
}

// The reaper stops what a dead test run left behind, and leaves alone a live run's server, a
// kept directory, a directory it did not write, and a recorded pid that now runs another
// program.
func TestReapStale(t *testing.T) {
	if _, err := exec.LookPath("ps"); err != nil {
		t.Skip("no ps here")
	}
	root := t.TempDir()
	old := tmpRoot
	tmpRoot = root
	t.Cleanup(func() { tmpRoot = old })

	orphan, orphanExited := sleeper(t)
	reused, reusedExited := sleeper(t)
	dead := strconv.Itoa(deadPID(t))
	mk := func(name string, files map[string]string) string {
		dir := filepath.Join(root, tmpPrefix+name)
		if err := os.Mkdir(dir, 0o700); err != nil {
			t.Fatal(err)
		}
		for f, content := range files {
			if err := os.WriteFile(filepath.Join(dir, f), []byte(content), 0o600); err != nil {
				t.Fatal(err)
			}
		}
		return dir
	}
	stale := mk("stale", map[string]string{
		ownerFile: dead,
		// The second pid is recorded as corrosion but runs sleep: a reused pid.
		childrenFile: fmt.Sprintf("%d sleep\n%d corrosion\n", orphan.Process.Pid, reused.Process.Pid),
	})
	live := mk("live", map[string]string{ownerFile: strconv.Itoa(os.Getpid())})
	kept := mk("kept", map[string]string{ownerFile: dead, keptFile: ""})
	foreign := mk("foreign", nil)
	garbled := mk("garbled", map[string]string{ownerFile: "not a pid"})
	unrelated := filepath.Join(root, "other-dir")
	if err := os.Mkdir(unrelated, 0o700); err != nil {
		t.Fatal(err)
	}

	reapStale()

	if !gone(stale) {
		t.Error("the dead run's directory is still there")
	}
	if !exitedWithin(orphanExited, 5*time.Second) {
		t.Error("the dead run's process is still running")
	}
	if exitedWithin(reusedExited, 200*time.Millisecond) {
		t.Error("a pid recorded for another program was killed")
	}
	for _, dir := range []string{live, kept, foreign, garbled, unrelated} {
		if gone(dir) {
			t.Errorf("%s was removed", filepath.Base(dir))
		}
	}
}

// Stop ends the processes and removes the directory; with MESHUPTIME_ACC_KEEP it keeps the
// directory and marks it so the reaper leaves it alone.
func TestStop(t *testing.T) {
	sleep, err := exec.LookPath("sleep")
	if err != nil {
		t.Skip("no sleep here")
	}
	for _, keep := range []bool{false, true} {
		t.Run(fmt.Sprintf("keep=%v", keep), func(t *testing.T) {
			if keep {
				t.Setenv("MESHUPTIME_ACC_KEEP", "1")
			} else {
				t.Setenv("MESHUPTIME_ACC_KEEP", "")
			}
			s := &Server{dir: filepath.Join(t.TempDir(), "server")}
			if err := os.Mkdir(s.dir, 0o700); err != nil {
				t.Fatal(err)
			}
			for _, name := range []string{"corrosion", "meshuptime"} {
				if err := s.spawn(name, sleep, "60"); err != nil {
					t.Fatal(err)
				}
			}
			procs := s.procs
			children, _ := os.ReadFile(filepath.Join(s.dir, childrenFile))
			if want := fmt.Sprintf("%d sleep\n%d sleep\n", procs[0].cmd.Process.Pid, procs[1].cmd.Process.Pid); string(children) != want {
				t.Errorf("%s: %q; want %q", childrenFile, children, want)
			}

			start := time.Now()
			s.Stop()
			if took := time.Since(start); took > 4*time.Second {
				t.Errorf("Stop took %s; SIGTERM should have been enough", took)
			}
			for _, p := range procs {
				if !exitedWithin(p.done, 0) {
					t.Errorf("%s still running", p.name)
				}
			}
			if keep {
				if gone(filepath.Join(s.dir, keptFile)) {
					t.Error("kept directory not marked")
				}
			} else if !gone(s.dir) {
				t.Error("directory not removed")
			}
		})
	}
}

// A failed start shows the end of each log.
func TestLogTails(t *testing.T) {
	s := &Server{dir: t.TempDir()}
	var long []string
	for i := 1; i <= 30; i++ {
		long = append(long, fmt.Sprintf("corrosion line %d", i))
	}
	_ = os.WriteFile(filepath.Join(s.dir, "corrosion.log"), []byte(strings.Join(long, "\n")+"\n"), 0o600)
	_ = os.WriteFile(filepath.Join(s.dir, "meshuptime.log"), []byte("listening\nready\n"), 0o600)
	got := s.logTails()
	for _, want := range []string{"corrosion.log (last 25 lines)", "corrosion line 6\n", "corrosion line 30", "meshuptime.log (last 2 lines)", "ready"} {
		if !strings.Contains(got, want) {
			t.Errorf("missing %q in:\n%s", want, got)
		}
	}
	if strings.Contains(got, "corrosion line 5\n") {
		t.Errorf("more than 25 lines:\n%s", got)
	}
}
