#!/usr/bin/env bash
set -euo pipefail
cd /app

cat > hierarchical_model.stan <<'STAN'
data {
  int<lower=1> N;
  array[N] int<lower=0> n;
  array[N] int<lower=0> y;
}
transformed data {
  int M = max(n);
  vector[M] offsets = linspaced_vector(M, 0, M - 1);
  vector[M] successes = rep_vector(0, M);
  vector[M] failures = rep_vector(0, M);
  vector[M] trials = rep_vector(0, M);
  for (i in 1:N) {
    for (j in 1:n[i]) {
      trials[j] += 1;
      if (j <= y[i]) successes[j] += 1;
      if (j <= n[i] - y[i]) failures[j] += 1;
    }
  }
}
parameters {
  real<lower=0, upper=1> mu;
  real log_k;
}
transformed parameters {
  real alpha = mu * exp(log_k);
  real beta = (1 - mu) * exp(log_k);
}
model {
  // The Jacobian of (mu, log_k) -> (alpha, beta) is k^2.
  target += -0.5 * log_k;
  // Expand beta-binomial rising factorials to avoid subtracting large log-gammas.
  target += dot_product(successes, log(alpha + offsets))
          + dot_product(failures, log(beta + offsets))
          - dot_product(trials, log(exp(log_k) + offsets));
}
generated quantities {
  vector[N] theta;
  for (i in 1:N)
    theta[i] = beta_rng(alpha + y[i], beta + n[i] - y[i]);
}
STAN

cat > analysis.R <<'RSCRIPT'
library(rstan)
stopifnot(packageVersion("rstan") == "2.32.7")
set.seed(1)
groups <- read.csv("/app/data.csv")
stopifnot(all(groups$y >= 0), all(groups$y <= groups$n))
model <- stan_model("/app/hierarchical_model.stan", auto_write = TRUE)
fit <- rstan::sampling(
    model, data = list(N = nrow(groups), n = groups$n, y = groups$y),
    chains = 4, cores = 4, iter = 100000, warmup = 50000, seed = 1,
    pars = c("alpha", "beta"), control = list(adapt_delta = 0.95), refresh = 25000
)
diagnostics <- rstan::get_sampler_params(fit, inc_warmup = FALSE)
stopifnot(all(vapply(diagnostics, function(x) all(x[, "divergent__"] == 0), logical(1))))
stopifnot(all(summary(fit, pars = c("alpha", "beta"))$summary[, "Rhat"] < 1.01))
draws <- rstan::extract(fit, pars = c("alpha", "beta"), permuted = FALSE)
stopifnot(all(dim(draws) == c(50000, 4, 2)), all(is.finite(draws)), all(draws > 0))
for (parameter in c("alpha", "beta")) {
    estimate <- mean(draws[, , parameter])
    writeLines(sprintf("%.17g", estimate), sprintf("/app/posterior_%s_mean.txt", parameter))
}
RSCRIPT

# The upstream range checks are conditional on the files already existing.
Rscript /app/analysis.R
sha256sum posterior_alpha_mean.txt posterior_beta_mean.txt > /tmp/posterior.sha256
/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
sha256sum -c /tmp/posterior.sha256
