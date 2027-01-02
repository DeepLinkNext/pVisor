"""Application assertions for the pinned, unmodified Awesome Compose examples."""

import http.client
import json
import re
import secrets
import time
import urllib.parse

# Cases without an application assertion must never be counted as deployments.
PORTS = {
    "angular": ("web", 4200),
    "apache-php": ("web", 80),
    "django": ("web", 8000),
    "elasticsearch-logstash-kibana": ("elasticsearch", 9200),
    "fastapi": ("api", 8000),
    "flask": ("web", 8000),
    "flask-redis": ("web", 8000),
    "gitea-postgres": ("gitea", 3000),
    "nextcloud-postgres": ("nc", 80),
    "nextcloud-redis-mariadb": ("nc", 80),
    "nginx-aspnet-mysql": ("proxy", 80),
    "nginx-flask-mongo": ("web", 80),
    "nginx-flask-mysql": ("proxy", 80),
    "nginx-golang": ("proxy", 80),
    "nginx-golang-mysql": ("proxy", 80),
    "nginx-golang-postgres": ("proxy", 80),
    "nginx-nodejs-redis": ("nginx", 80),
    "nginx-wsgi-flask": ("nginx-proxy", 80),
    "postgresql-pgadmin": ("pgadmin", 80),
    "prometheus-grafana": ("grafana", 3000),
    "react-express-mongodb": ("frontend", 3000),
    "react-express-mysql": ("frontend", 3000),
    "react-java-mysql": ("frontend", 3000),
    "react-nginx": ("frontend", 80),
    "react-rust-postgres": ("frontend", 3000),
    "sparkjava": ("sparkjava", 8080),
    "sparkjava-mysql": ("backend", 8080),
    "spring-postgres": ("backend", 8080),
    "vuejs": ("web", 8080),
    "wordpress-mysql": ("wordpress", 80),
}


def request(port, path, form=None):
    # No HTTP proxy, redirects, automatic credential forwarding or remote host.
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        if form is None:
            # CRA's development proxy routes non-HTML requests by Accept.
            headers = (
                {"Accept": "application/json, text/plain, */*"} if path.startswith("/api") else {}
            )
            conn.request("GET", path, headers=headers)
        else:
            conn.request(
                "POST",
                path,
                urllib.parse.urlencode(form),
                {"Content-Type": "application/x-www-form-urlencoded"},
            )
        response = conn.getresponse()
        return response.status, response.read(1024 * 1024).decode(errors="replace")
    finally:
        conn.close()


def wait_for(port, path, accept, deadline, *, check_services=None):
    last = "no response"
    while time.monotonic() < deadline:
        try:
            status, body = request(port, path)
            last = f"HTTP {status}, unexpected content"
            if status == 200 and accept(body):
                return body
        except (OSError, http.client.HTTPException, ValueError, KeyError) as exc:
            last = type(exc).__name__
        if check_services:
            check_services()
        time.sleep(1)
    # A response body may include generated credentials or installation tokens.
    raise RuntimeError(f"{path}: {last}")


def probe(case, port_for, execute, deadline, *, check_services=None):
    port = port_for(*PORTS[case])

    def wait(port, path, accept):
        return wait_for(port, path, accept, deadline, check_services=check_services)

    def get(path, accept):
        return wait(port, path, accept)

    def marker(path, value):
        return get(path, lambda body: value in body)

    if case == "fastapi":
        get("/", lambda body: json.loads(body) == {"message": "OK"})
        marker("/openapi.json", "hello_world")
        return "FastAPI JSON and OpenAPI route"
    if case == "django":
        marker("/admin/login/", "csrfmiddlewaretoken")
        return "Django admin login form"
    if case in {"flask", "nginx-wsgi-flask"}:
        get("/", lambda body: body.strip() == "Hello World!")
        return "Flask greeting"
    if case == "apache-php":
        marker("/", "<h1>Hello World!</h1>")
        return "Apache executed index.php"
    if case in {"flask-redis", "nginx-nodejs-redis"}:
        if case == "nginx-nodejs-redis":
            # One ready upstream can return 200 while the next Nginx worker
            # still has no live upstreams. Check both before the measured pair.
            for service in ("web1", "web2"):
                wait(
                    port_for(service, 5000),
                    "/",
                    lambda body, name=service: re.fullmatch(
                        rf"{name}: Number of visits is: \d+", body.strip()
                    ),
                )
        pattern = (
            r"This webpage has been viewed (\d+) time\(s\)"
            if case == "flask-redis"
            else r"web[12]: Number of visits is: (\d+)"
        )
        first = get("/", lambda body: re.fullmatch(pattern, body.strip()))
        count = int(re.fullmatch(pattern, first.strip())[1])
        status, second = request(port, "/")
        match = re.fullmatch(pattern, second.strip())
        if status != 200 or not match or int(match[1]) != count + 1:
            raise RuntimeError("second HTTP request did not increment the Redis counter")
        return "two requests incremented the Redis counter"
    if case == "spring-postgres":
        marker("/", "Hello from Docker!")
        rows = execute(
            "db",
            'PGPASSWORD="$POSTGRES_PASSWORD" psql -h 127.0.0.1 -U "${POSTGRES_USER:-postgres}" '
            '-d "$POSTGRES_DB" -Atc "SELECT name FROM greetings ORDER BY id"',
        )
        if rows.strip() != "Docker":
            raise RuntimeError("unexpected Spring PostgreSQL seed rows")
        return "application greeting and PostgreSQL seed row"
    if case in {"nginx-golang", "sparkjava"}:
        marker("/", "Hello from Docker!")
        return "application greeting"
    if case in {
        "nginx-golang-mysql",
        "nginx-golang-postgres",
        "nginx-aspnet-mysql",
        "sparkjava-mysql",
    }:
        get("/", lambda body: sorted(json.loads(body)) == [f"Blog post #{i}" for i in range(5)])
        return "returned all five database-backed posts"
    if case == "nginx-flask-mysql":
        get("/", lambda body: all(f"Blog post #{i}" in body for i in range(1, 5)))
        return "Nginx and Flask returned four MariaDB posts"
    if case == "nginx-flask-mongo":
        marker("/", "Hello from the MongoDB client!")
        return "Flask confirmed MongoDB through Nginx"
    if case == "elasticsearch-logstash-kibana":
        # The sample imports a file, not UDP traffic. Check both published
        # endpoints, then require actual ingested nginx documents.
        for protocol in ("tcp", "udp"):
            if port_for("logstash", f"5000/{protocol}") != 5000:
                raise RuntimeError(f"missing Logstash 5000/{protocol} publication")
        get("/_cluster/health", lambda body: json.loads(body)["status"] in {"green", "yellow"})

        def ingested(body):
            events = json.loads(body)["pipelines"]["main"]["events"]
            return isinstance(events, dict) and events.get("out", 0) > 0

        wait(
            port_for("logstash", 9600),
            "/_node/stats/pipelines",
            ingested,
        )
        get(
            "/nginx/_search?size=10",
            lambda body: any(
                "/downloads/product_" in hit["_source"].get("request", "")
                for hit in json.loads(body)["hits"]["hits"]
            ),
        )
        wait(
            port_for("kibana", 5601),
            "/api/status",
            lambda body: json.loads(body)["status"]["overall"]["level"] == "available",
        )
        return "Logstash pipeline output, indexed nginx requests and Kibana availability"
    if case == "prometheus-grafana":
        get("/api/health", lambda body: json.loads(body)["database"] == "ok")
        wait(
            port_for("prometheus", 9090),
            "/api/v1/query?query=up",
            lambda body: any(
                item["metric"]["job"] == "prometheus" and item["value"][1] == "1"
                for item in json.loads(body)["data"]["result"]
            ),
        )
        return "Grafana database health and Prometheus self-scrape"
    if case in {"postgresql-pgadmin", "gitea-postgres"}:
        if case == "postgresql-pgadmin":
            marker("/login", "pgAdmin")
            service = "postgres"
        else:
            get("/api/healthz", lambda body: json.loads(body)["status"] == "pass")
            service = "db"
        # The entrypoint starts a temporary socket-only server before the TCP service.
        while time.monotonic() < deadline:
            result = execute(
                service,
                'if pg_isready -q -h 127.0.0.1 -U "$POSTGRES_USER" -d "$POSTGRES_DB"; then '
                'PGPASSWORD="$POSTGRES_PASSWORD" psql -h 127.0.0.1 -U "$POSTGRES_USER" '
                '-d "$POSTGRES_DB" -Atc "SELECT 42"; fi',
            )
            if result.strip() == "42":
                return "application HTTP endpoint and independent PostgreSQL SELECT"
            time.sleep(1)
        raise RuntimeError("PostgreSQL SELECT did not return 42")
    if case == "wordpress-mysql":
        marker("/wp-admin/install.php", 'name="weblog_title"')
        password = secrets.token_urlsafe(24)
        status, body = request(
            port,
            "/wp-admin/install.php?step=2",
            {
                "weblog_title": "pVisor live deployment",
                "user_name": "liveadmin",
                "admin_password": password,
                "admin_password2": password,
                "admin_email": "live@example.invalid",
                "blog_public": "0",
                "pw_weak": "1",
                "Submit": "Install WordPress",
            },
        )
        if status != 200 or "wordpress has been installed" not in body.lower():
            raise RuntimeError("WordPress installation failed")
        marker("/", "pVisor live deployment")
        return "WordPress installation and database-backed site title"
    if case.startswith("nextcloud-"):
        get("/status.php", lambda body: json.loads(body)["installed"] is False)
        database = (
            '--database pgsql --database-host db --database-name "$POSTGRES_DB" '
            '--database-user "$POSTGRES_USER" --database-pass "$POSTGRES_PASSWORD"'
            if case == "nextcloud-postgres"
            else '--database mysql --database-host db --database-name "$MYSQL_DATABASE" '
            '--database-user "$MYSQL_USER" --database-pass "$MYSQL_PASSWORD"'
        )
        execute(
            "nc",
            "cd /var/www/html; php occ maintenance:install "
            + database
            + " --admin-user liveadmin --admin-pass \"$(php -r 'echo bin2hex(random_bytes(20));')\"",
            user="www-data",
        )
        get("/status.php", lambda body: json.loads(body)["installed"] is True)
        if (
            case == "nextcloud-redis-mariadb"
            and execute("redis", "redis-cli ping").strip() != "PONG"
        ):
            raise RuntimeError("Redis did not acknowledge PING")
        return "Nextcloud installed using the declared database"
    if case in {"angular", "vuejs"} or case.startswith("react-"):
        title = {"angular": "Angular", "vuejs": "Vite App"}.get(case, "React App")
        html = marker("/", f"<title>{title}</title>")
        script = re.search(r'<script[^>]*\bsrc="(/?[\w./-]+\.js|/src/main\.ts)"', html)
        if not script:
            raise RuntimeError("no frontend script")
        get(
            "/" + script[1].lstrip("/"),
            lambda body: len(body) > 64 and "<!doctype" not in body.lower()[:100],
        )
        if case == "react-express-mysql":
            get("/api/", lambda body: json.loads(body)["message"].startswith("Hello from MySQL "))
        elif case == "react-express-mongodb":
            get("/api", lambda body: isinstance(json.loads(body)["data"], list))
        elif case == "react-java-mysql":
            get("/api", lambda body: json.loads(body)["id"] == 1)
        elif case == "react-rust-postgres":
            get("/api/users", lambda body: isinstance(json.loads(body), list))
        return "frontend HTML and script" + (
            " plus API response" if case.startswith("react-") and case != "react-nginx" else ""
        )
    raise RuntimeError("no application oracle")
