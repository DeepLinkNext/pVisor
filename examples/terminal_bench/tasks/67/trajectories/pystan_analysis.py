import json
from importlib.metadata import version
from pathlib import Path

import numpy as np
import stan


def model_code():
    code = Path("gp_rstan.R").read_text().split('stan_code <- "', 1)[1].split('"', 1)[0]
    # Keep K and L_K local instead of serializing two N x N matrices per draw.
    prefix, rest = code.split("transformed parameters {")
    matrices, body = rest.split("}\n\nmodel {")
    # Predictions need the same factor, but only y_new belongs in the output.
    density, predictions = body.split("if (N_new > 0) {")
    return prefix + "model {" + matrices + density + "if (N_new > 0) {" + matrices + predictions


def design(x):
    return np.column_stack((np.ones(len(x)), x[:, :2]))


def main():
    if version("pystan") != "3.10.0":
        raise RuntimeError("Expected PyStan 3.10.0")
    meta = json.loads(Path("meta_public.json").read_text())
    x = np.loadtxt("train_X.csv", delimiter=",", skiprows=1, ndmin=2)
    x_new = np.loadtxt("test_X.csv", delimiter=",", skiprows=1, ndmin=2)
    y = np.loadtxt("train_y.csv", delimiter=",", skiprows=1)
    data = dict(
        N=len(x), D=x.shape[1], P=meta["P"], jitter=meta["jitter"],
        X=x, H=design(x), y=y, N_new=len(x_new), X_new=x_new, H_new=design(x_new),
    )
    posterior = stan.build(model_code(), data=data, random_seed=1)
    fit = posterior.sample(
        num_chains=4, num_warmup=1000, num_samples=1000, num_thin=2,
        delta=0.93, max_depth=14, gamma=0.05, kappa=0.75, t0=10,
        init_buffer=100, term_buffer=50, window=25, init_radius=0.1,
        save_warmup=False, refresh=200,
    )
    for name in ("alpha", "sigma", "rho", "beta"):
        draws = fit[name]
        if draws.shape[-1] != 2000 or not np.isfinite(draws).all():
            raise ValueError(f"Invalid posterior draws for {name}")
        np.savetxt(f"{name}_est.csv", np.atleast_1d(draws.mean(axis=-1)))


if __name__ == "__main__":
    main()
