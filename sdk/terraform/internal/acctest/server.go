// Package acctest runs a throwaway standalone meshuptime (a Corrosion agent plus `meshuptime
// serve`) for acceptance tests, from the MeshUptime checkout that contains the provider.
//
// With MESHUPTIME_ENDPOINT and MESHUPTIME_TOKEN set, the tests use that server instead and
// nothing is started. Otherwise MESHUPTIME_SRC can point to a different MeshUptime checkout:
//
//	MESHUPTIME_BIN            default $MESHUPTIME_SRC/target/debug/meshuptime
//	MESHUPTIME_CORROSION_BIN  default $MESHUPTIME_SRC/target/corrosion/v1.0.0/<triple>/corrosion
//	MESHUPTIME_SCHEMAS        default $MESHUPTIME_SRC/schemas/corrosion
//
// Every run uses fresh ports and a fresh temp directory, so it never touches another instance.
// Set MESHUPTIME_ACC_KEEP=1 to keep the directory (configs, data and logs) after the run.
package acctest

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	EnvEndpoint = "MESHUPTIME_ENDPOINT"
	EnvToken    = "MESHUPTIME_TOKEN"
)

// Server is a running throwaway meshuptime.
type Server struct {
	Endpoint string
	Token    string
	dir      string
	procs    []*proc
}

type proc struct {
	name string
	cmd  *exec.Cmd
	done chan struct{} // closed when the process has exited
	err  error         // its exit status, once done is closed
}

// Setup makes sure MESHUPTIME_ENDPOINT and MESHUPTIME_TOKEN name a server: either the ones
// already set, or a throwaway server started here. stop shuts down whatever Setup started.
func Setup() (stop func(), err error) {
	if os.Getenv(EnvEndpoint) != "" && os.Getenv(EnvToken) != "" {
		return func() {}, nil
	}
	s, err := Start()
	if err != nil {
		return nil, err
	}
	os.Setenv(EnvEndpoint, s.Endpoint)
	os.Setenv(EnvToken, s.Token)
	return s.Stop, nil
}

func meshuptimeRoot() string {
	_, file, _, _ := runtime.Caller(0)
	return filepath.Join(filepath.Dir(file), "..", "..", "..", "..")
}

func envOr(key, fallback string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return fallback
}

func hostTriple() string {
	switch runtime.GOOS + "/" + runtime.GOARCH {
	case "darwin/arm64":
		return "aarch64-apple-darwin"
	case "linux/amd64":
		return "x86_64-unknown-linux-gnu"
	case "linux/arm64":
		return "aarch64-unknown-linux-gnu"
	}
	return "unsupported"
}

// Start launches Corrosion and meshuptime and waits until meshuptime is ready.
func Start() (*Server, error) {
	src := envOr("MESHUPTIME_SRC", meshuptimeRoot())
	bin := envOr("MESHUPTIME_BIN", filepath.Join(src, "target", "debug", "meshuptime"))
	corrosion := envOr("MESHUPTIME_CORROSION_BIN", filepath.Join(src, "target", "corrosion", "v1.0.0", hostTriple(), "corrosion"))
	schemas := envOr("MESHUPTIME_SCHEMAS", filepath.Join(src, "schemas", "corrosion"))
	for what, p := range map[string]string{
		"meshuptime binary (cargo build -p meshuptime-server, or set MESHUPTIME_BIN)":                     bin,
		"Corrosion binary (cargo xtask corrosion fetch in meshuptime, or set MESHUPTIME_CORROSION_BIN)":   corrosion,
		"Corrosion schema directory (set MESHUPTIME_SRC to a meshuptime checkout, or MESHUPTIME_SCHEMAS)": schemas,
	} {
		if _, err := os.Stat(p); err != nil {
			return nil, fmt.Errorf("acceptance server: no %s at %s", what, p)
		}
	}

	reapStale()
	// A short path under /tmp: the Corrosion admin socket path must fit in sun_path.
	dir, err := os.MkdirTemp(tmpRoot, tmpPrefix+"*")
	if err != nil {
		return nil, err
	}
	s := &Server{dir: dir}
	if err := os.WriteFile(filepath.Join(dir, ownerFile), []byte(strconv.Itoa(os.Getpid())), 0o600); err != nil {
		return nil, err
	}
	fail := func(err error) (*Server, error) {
		logs := s.logTails()
		s.Stop()
		return nil, fmt.Errorf("acceptance server: %w\n%s", err, logs)
	}

	corrosionToken := randomHex(32)
	apiPort, err := freeTCP()
	if err != nil {
		return fail(err)
	}
	gossipPort, err := freeUDP()
	if err != nil {
		return fail(err)
	}
	httpPort, err := freeTCP()
	if err != nil {
		return fail(err)
	}
	metricsPort, err := freeTCP()
	if err != nil {
		return fail(err)
	}

	gossip := fmt.Sprintf("127.0.0.1:%d", gossipPort)
	corrosionConfig := fmt.Sprintf(`[db]
path = %q
schema_paths = [%q]

[gossip]
addr = %q
external_addr = %q
client_addr = "127.0.0.1:0"
bootstrap = []
plaintext = true

[api]
addr = "127.0.0.1:%d"
authz.bearer-token = %q

[admin]
path = %q

[log]
colors = false
`, filepath.Join(dir, "corrosion.db"), schemas, gossip, gossip, apiPort, corrosionToken, filepath.Join(dir, "admin.sock"))

	if err := os.MkdirAll(filepath.Join(dir, "data"), 0o700); err != nil {
		return fail(err)
	}
	files := map[string]string{
		"corrosion.toml":  corrosionConfig,
		"corrosion.token": corrosionToken + "\n",
	}
	files["meshuptime.toml"] = fmt.Sprintf(`[node]
name = "tf-acc"
data_dir = %q

[http]
listen = "127.0.0.1:%d"

[metrics]
listen = "127.0.0.1:%d"

[corrosion]
api_url = "http://127.0.0.1:%d/"
bearer_token_file = %q

[log]
format = "json"
`, filepath.Join(dir, "data"), httpPort, metricsPort, apiPort, filepath.Join(dir, "corrosion.token"))
	for name, content := range files {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(content), 0o600); err != nil {
			return fail(err)
		}
	}

	if err := s.spawn("corrosion", corrosion, "agent", "-c", filepath.Join(dir, "corrosion.toml")); err != nil {
		return fail(err)
	}
	if err := s.spawn("meshuptime", bin, "serve", "--config", filepath.Join(dir, "meshuptime.toml")); err != nil {
		return fail(err)
	}
	s.Endpoint = fmt.Sprintf("http://127.0.0.1:%d", httpPort)
	if err := s.waitReady(90 * time.Second); err != nil {
		return fail(err)
	}
	// Use the same scoped cluster credential an operator would give Terraform.
	// The acceptance suite should fail if any resource needs an undeclared scope.
	args := []string{"tokens", "create", "--config", filepath.Join(dir, "meshuptime.toml"), "--name", "terraform-acceptance"}
	for _, scope := range []string{"monitors:write", "notifications:write", "incidents:write", "status_pages:write", "announcements:write", "system:read", "nodes:read", "mesh:read"} {
		args = append(args, "--scope", scope)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	mint := exec.CommandContext(ctx, bin, args...)
	mint.Env = withoutPrefix(os.Environ(), "MESHUPTIME__", "RUST_LOG=")
	raw, err := mint.Output()
	if err != nil {
		return fail(fmt.Errorf("creating the test cluster credential: %w", err))
	}
	s.Token = strings.TrimSpace(string(raw))
	if !strings.HasPrefix(s.Token, "muc_") {
		return fail(errors.New("creating the test cluster credential: CLI returned no cluster token"))
	}
	return s, nil
}

func (s *Server) spawn(name, bin string, args ...string) error {
	log, err := os.Create(filepath.Join(s.dir, name+".log"))
	if err != nil {
		return err
	}
	cmd := exec.Command(bin, args...)
	cmd.Dir = s.dir
	cmd.Stdout = log
	cmd.Stderr = log
	cmd.Env = withoutPrefix(os.Environ(), "MESHUPTIME__", "RUST_LOG=")
	if err := cmd.Start(); err != nil {
		log.Close()
		return fmt.Errorf("starting %s: %w", name, err)
	}
	p := &proc{name: name, cmd: cmd, done: make(chan struct{})}
	// Recorded so a later run can stop it if this test process dies without Stop.
	f, err := os.OpenFile(filepath.Join(s.dir, childrenFile), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err == nil {
		fmt.Fprintf(f, "%d %s\n", cmd.Process.Pid, filepath.Base(bin))
		f.Close()
	}
	go func() {
		p.err = cmd.Wait()
		log.Close()
		close(p.done)
	}()
	s.procs = append(s.procs, p)
	return nil
}

// withoutPrefix drops variables that would override the generated configuration.
func withoutPrefix(env []string, prefixes ...string) []string {
	out := env[:0:0]
	for _, kv := range env {
		drop := false
		for _, p := range prefixes {
			drop = drop || strings.HasPrefix(kv, p)
		}
		if !drop {
			out = append(out, kv)
		}
	}
	return out
}

func (s *Server) waitReady(within time.Duration) error {
	ctx, cancel := context.WithTimeout(context.Background(), within)
	defer cancel()
	hc := &http.Client{Timeout: 2 * time.Second}
	last := "no answer"
	for {
		for _, p := range s.procs {
			select {
			case <-p.done:
				return fmt.Errorf("%s exited during startup: %v", p.name, p.err)
			default:
			}
		}
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, s.Endpoint+"/readyz", nil)
		if resp, err := hc.Do(req); err == nil {
			resp.Body.Close()
			if resp.StatusCode == http.StatusOK {
				return nil
			}
			last = resp.Status
		} else {
			last = err.Error()
		}
		select {
		case <-ctx.Done():
			return fmt.Errorf("%s/readyz not ready within %s (last: %s)", s.Endpoint, within, last)
		case <-time.After(200 * time.Millisecond):
		}
	}
}

// Stop shuts both processes down (SIGTERM, then SIGKILL after 5 s) and removes the directory
// unless MESHUPTIME_ACC_KEEP is set.
func (s *Server) Stop() {
	for i := len(s.procs) - 1; i >= 0; i-- {
		p := s.procs[i]
		_ = p.cmd.Process.Signal(syscall.SIGTERM)
		select {
		case <-p.done:
		case <-time.After(5 * time.Second):
			_ = p.cmd.Process.Kill()
			<-p.done
		}
	}
	s.procs = nil
	if s.dir == "" {
		return
	}
	if os.Getenv("MESHUPTIME_ACC_KEEP") != "" {
		_ = os.WriteFile(filepath.Join(s.dir, keptFile), nil, 0o600)
		fmt.Fprintf(os.Stderr, "acceptance server files kept in %s\n", s.dir)
		return
	}
	_ = os.RemoveAll(s.dir)
}

func (s *Server) logTails() string {
	var b strings.Builder
	for _, name := range []string{"corrosion", "meshuptime"} {
		raw, err := os.ReadFile(filepath.Join(s.dir, name+".log"))
		if err != nil {
			continue
		}
		lines := strings.Split(strings.TrimSpace(string(raw)), "\n")
		if len(lines) > 25 {
			lines = lines[len(lines)-25:]
		}
		fmt.Fprintf(&b, "--- %s.log (last %d lines) ---\n%s\n", name, len(lines), strings.Join(lines, "\n"))
	}
	return b.String()
}

// tmpRoot holds the servers' directories; a variable so the reaper's test can use its own.
var tmpRoot = "/tmp"

const (
	tmpPrefix    = "mutf-"
	ownerFile    = "owner.pid"    // the test process that started the server
	childrenFile = "children.pid" // "<pid> <binary name>" per process
	keptFile     = "kept"         // MESHUPTIME_ACC_KEEP: leave the directory alone
)

// reapStale stops servers whose test process died without calling Stop (a -timeout panic,
// SIGKILL) and removes their directories. A recorded pid is signalled only while it still runs
// the binary it was recorded with, so a reused pid is left alone.
func reapStale() {
	dirs, _ := filepath.Glob(filepath.Join(tmpRoot, tmpPrefix+"*"))
	for _, dir := range dirs {
		if _, err := os.Stat(filepath.Join(dir, keptFile)); err == nil {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(dir, ownerFile))
		if err != nil {
			continue
		}
		owner, err := strconv.Atoi(strings.TrimSpace(string(raw)))
		if err != nil || alive(owner) {
			continue
		}
		children, _ := os.ReadFile(filepath.Join(dir, childrenFile))
		for _, line := range strings.Split(strings.TrimSpace(string(children)), "\n") {
			var pid int
			var name string
			if _, err := fmt.Sscanf(line, "%d %s", &pid, &name); err != nil || !runs(pid, name) {
				continue
			}
			_ = syscall.Kill(pid, syscall.SIGKILL)
		}
		_ = os.RemoveAll(dir)
	}
}

func alive(pid int) bool {
	err := syscall.Kill(pid, 0)
	return err == nil || errors.Is(err, syscall.EPERM)
}

// runs reports whether pid is alive and running a binary named name.
func runs(pid int, name string) bool {
	if !alive(pid) {
		return false
	}
	out, err := exec.Command("ps", "-o", "comm=", "-p", strconv.Itoa(pid)).Output()
	return err == nil && filepath.Base(strings.TrimSpace(string(out))) == name
}

func randomHex(n int) string {
	b := make([]byte, n)
	if _, err := rand.Read(b); err != nil {
		panic(err)
	}
	return hex.EncodeToString(b)
}

func freeTCP() (int, error) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port, nil
}

func freeUDP() (int, error) {
	c, err := net.ListenPacket("udp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer c.Close()
	addr, ok := c.LocalAddr().(*net.UDPAddr)
	if !ok {
		return 0, errors.New("not a UDP address")
	}
	return addr.Port, nil
}
