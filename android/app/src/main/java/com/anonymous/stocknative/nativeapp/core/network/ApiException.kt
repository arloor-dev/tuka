package com.anonymous.stocknative.nativeapp.core.network

class ApiException(
    message: String,
    cause: Throwable? = null,
    val statusCode: Int? = null,
) : Exception(message, cause)
