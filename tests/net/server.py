"""Test server for run.sh: plain HTTP, and HTTPS with an untrusted certificate."""
import http.server, ssl, sys, threading, time

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/slow":
            time.sleep(20)
        code = {"/missing": 404, "/moved": 302}.get(self.path, 200)
        body = ("path " + self.path).encode()
        self.send_response(code)
        if code == 302:
            self.send_header("Location", "/ok")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass

cert, key, ports = sys.argv[1:4]
plain = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
tls = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(cert, key)
tls.socket = ctx.wrap_socket(tls.socket, server_side=True)
threading.Thread(target=tls.serve_forever, daemon=True).start()
with open(ports, "w") as f:
    f.write(f"{plain.server_port} {tls.server_port}\n")
plain.serve_forever()
