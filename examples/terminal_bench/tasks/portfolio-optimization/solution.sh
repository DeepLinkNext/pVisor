#!/bin/bash
set -euo pipefail
cd /app
cat > portfolio_optimized.c <<'C'
#define NPY_NO_DEPRECATED_API NPY_1_7_API_VERSION
#include <Python.h>
#include <numpy/arrayobject.h>
#include <math.h>

static PyArrayObject *as_doubles(PyObject *obj, int ndim) {
    return (PyArrayObject *)PyArray_ContiguousFromObject(obj, NPY_DOUBLE, ndim, ndim);
}

static double dot(const double *x, const double *y, npy_intp n) {
    double sum = 0.0;
    for (npy_intp i = 0; i < n; ++i)
        sum += x[i] * y[i];
    return sum;
}

// Stream nested float lists without materializing a second dense matrix.
static int list_variance(PyObject *matrix, const double *x, npy_intp n, double *out) {
    if (!PyList_CheckExact(matrix) || PyList_GET_SIZE(matrix) != n)
        return 0;
    double variance = 0.0;
    for (npy_intp i = 0; i < n; ++i) {
        PyObject *row = PyList_GET_ITEM(matrix, i);
        if (!PyList_CheckExact(row) || PyList_GET_SIZE(row) != n)
            return 0;
        double sum = 0.0;
        for (npy_intp j = 0; j < n; ++j) {
            PyObject *value = PyList_GET_ITEM(row, j);
            if (!PyFloat_CheckExact(value))
                return 0;
            sum += PyFloat_AS_DOUBLE(value) * x[j];
        }
        variance += x[i] * sum;
    }
    *out = variance;
    return 1;
}

static PyObject *portfolio_risk_c(PyObject *self, PyObject *args) {
    PyObject *weights, *matrix;
    if (!PyArg_ParseTuple(args, "OO", &weights, &matrix))
        return NULL;
    PyArrayObject *w = as_doubles(weights, 1);
    if (!w)
        return NULL;
    npy_intp n = PyArray_SIZE(w);
    double variance;
    if (!list_variance(matrix, PyArray_DATA(w), n, &variance)) {
        PyArrayObject *cov = as_doubles(matrix, 2);
        if (!cov) {
            Py_DECREF(w);
            return NULL;
        }
        if (PyArray_SIZE(w) != n || PyArray_DIM(cov, 0) != n || PyArray_DIM(cov, 1) != n) {
            PyErr_SetString(PyExc_ValueError, "expected an n by n covariance matrix");
            Py_DECREF(cov);
            Py_DECREF(w);
            return NULL;
        }
        const double *x = PyArray_DATA(w), *data = PyArray_DATA(cov);
        variance = 0.0;
        for (npy_intp i = 0; i < n; ++i)
            variance += x[i] * dot(data + i * n, x, n);
        Py_DECREF(cov);
    }
    Py_DECREF(w);
    if (variance < 0.0) {
        PyErr_SetString(PyExc_ValueError, "negative portfolio variance");
        return NULL;
    }
    return PyFloat_FromDouble(sqrt(variance));
}

static PyObject *portfolio_return_c(PyObject *self, PyObject *args) {
    PyObject *weights, *returns;
    if (!PyArg_ParseTuple(args, "OO", &weights, &returns))
        return NULL;
    PyArrayObject *w = as_doubles(weights, 1);
    if (!w)
        return NULL;
    PyArrayObject *r = as_doubles(returns, 1);
    PyObject *result = NULL;
    if (r) {
        if (PyArray_SIZE(w) != PyArray_SIZE(r))
            PyErr_SetString(PyExc_ValueError, "weights and returns must have equal length");
        else
            result = PyFloat_FromDouble(dot(PyArray_DATA(w), PyArray_DATA(r), PyArray_SIZE(w)));
        Py_DECREF(r);
    }
    Py_DECREF(w);
    return result;
}

static PyMethodDef methods[] = {
    {"portfolio_risk_c", portfolio_risk_c, METH_VARARGS, "Calculate portfolio risk."},
    {"portfolio_return_c", portfolio_return_c, METH_VARARGS, "Calculate expected return."},
    {NULL, NULL, 0, NULL}
};

static struct PyModuleDef module = {
    PyModuleDef_HEAD_INIT, "portfolio_optimized_c", NULL, -1, methods
};

PyMODINIT_FUNC PyInit_portfolio_optimized_c(void) {
    import_array();
    return PyModule_Create(&module);
}
C

cat > portfolio_optimized.py <<'PY'
import portfolio_optimized_c as _native

__all__ = ["portfolio_risk_c", "portfolio_return_c"]


def portfolio_risk_c(weights, cov_matrix):
    return _native.portfolio_risk_c(weights, cov_matrix)


def portfolio_return_c(weights, expected_returns):
    return _native.portfolio_return_c(weights, expected_returns)
PY

python3 setup.py build_ext --inplace
python3 -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
