#!/bin/bash
set -euo pipefail
cd /app
cat > ars.R <<'RSCRIPT'
log_values <- function(density, x) {
  y <- density(x)
  if (!is.numeric(y) || length(y) != length(x) || any(!is.finite(y) | y <= 0))
    stop("Expected a vectorized positive finite density on the interval")
  log(y)
}

envelope <- function(x, y) {
  dx <- diff(x)
  slopes <- diff(y) / dx
  if (any(diff(slopes) > 1e-7)) stop("Density is not log-concave")

  # Extending the previous secant bounds a concave function from above.
  # On the first interval extend the second secant backwards instead.
  slope <- c(slopes[2], slopes[-length(slopes)])
  left <- x[-length(x)]
  intercept <- y[-length(y)]
  intercept[1] <- y[2] - slope[1] * dx[1]
  span <- abs(slope) * dx
  log_mass <- intercept + pmax(slope * dx, 0) + log(dx)
  nz <- span > 0
  log_mass[nz] <- log_mass[nz] + log(-expm1(-span[nz]) / span[nz])
  list(left=left, width=dx, slope=slope, intercept=intercept,
       weights=exp(log_mass - max(log_mass)))
}

propose <- function(hull) {
  i <- sample.int(length(hull$weights), 1, prob=hull$weights)
  w <- hull$width[i]
  s <- hull$slope[i]
  u <- runif(1)
  distance <- if (s == 0) u*w else -log1p(u * expm1(-abs(s)*w)) / abs(s)
  offset <- if (s > 0) w - distance else distance
  c(hull$left[i] + offset, hull$intercept[i] + s*offset)
}

ars <- function(density, domain, n) {
  if (!is.function(density) || !is.numeric(n) || length(n) != 1 ||
      !is.finite(n) || n < 1 || n != floor(n)) stop("Invalid density or sample count")
  if (!is.numeric(domain) || length(domain) != 2 || !all(is.finite(domain)) ||
      domain[1] >= domain[2]) stop("Expected an increasing finite interval")
  x <- seq(domain[1], domain[2], length.out=17)
  y <- log_values(density, x)
  hull <- envelope(x, y)
  samples <- numeric(n)
  accepted <- 0
  for (attempt in seq_len(100*n)) {
    draw <- propose(hull)
    value <- log_values(density, draw[1])
    if (value > draw[2] + 1e-8) stop("Density is not log-concave")
    if (log(runif(1)) <= value - draw[2]) {
      accepted <- accepted + 1
      samples[accepted] <- draw[1]
      if (accepted == n) return(samples)
    } else {
      i <- findInterval(draw[1], x)
      x <- append(x, draw[1], after=i)
      y <- append(y, value, after=i)
      hull <- envelope(x, y)
    }
  }
  stop("Sampling budget exhausted")
}

test <- function() {
  set.seed(42)
  stopifnot(all(envelope(0:3, rep(0, 4))$weights == 1))
  mixture <- function(x) dnorm(x - 2) + dnorm(x + 2)
  stopifnot(inherits(try(ars(mixture, c(-10, 10), 1), silent=TRUE), "try-error"))
  check <- function(name, samples, mu) {
    ok <- abs(mean(samples) - mu) < 0.05 && abs(sd(samples) - 1) < 0.05
    cat(sprintf("%s: %s mean=%.5f sd=%.5f\n", name, if (ok) "PASS" else "FAIL",
                mean(samples), sd(samples)))
    stopifnot(ok)
    writeLines(sprintf("%.10f", samples), paste0(name, "_samples.txt"))
  }
  check("normal", ars(dnorm, c(-8, 8), 10000), 0)
  check("exponential", ars(dexp, c(0, 30), 10000), 1)
}
RSCRIPT
Rscript -e 'source("ars.R"); test()'
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
