package com.anonymous.stocknative.nativeapp.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.autofill.AutofillNode
import androidx.compose.ui.autofill.AutofillType
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.Modifier
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalAutofill
import androidx.compose.ui.platform.LocalAutofillTree
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun LoginCard(
    authenticating: Boolean,
    error: String?,
    onLogin: suspend (username: String, password: String) -> Unit,
) {
    var username by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var passwordVisible by remember { mutableStateOf(false) }
    var localError by remember { mutableStateOf<String?>(null) }
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    val autofill = LocalAutofill.current
    val autofillTree = LocalAutofillTree.current
    val usernameAutofillNode = remember(autofillTree) {
        AutofillNode(
            autofillTypes = listOf(AutofillType.Username),
            onFill = { username = it },
        ).also { autofillTree += it }
    }
    val passwordAutofillNode = remember(autofillTree) {
        AutofillNode(
            autofillTypes = listOf(AutofillType.Password),
            onFill = { password = it },
        ).also { autofillTree += it }
    }
    fun submitLogin() {
        val normalizedUsername = username.trim()
        if (normalizedUsername.isEmpty() || password.isEmpty()) {
            localError = "请输入用户名和密码"
            return
        }
        localError = null
        scope.launch {
            runCatching {
                onLogin(normalizedUsername, password)
            }.onFailure {
                localError = it.message ?: "登录失败"
            }
        }
    }

    SectionCard {
        Column(
            verticalArrangement = Arrangement.spacedBy(10.dp),
            modifier = Modifier
                .fillMaxWidth()
                // 无论宿主页面是否开启，都保证 login.* 的 testTag 暴露为 resource-id，方便 UI 自动化定位。
                .semantics { testTagsAsResourceId = true },
        ) {
            Text(
                text = "欢迎登录",
                style = MaterialTheme.typography.titleMedium,
                color = TextPrimary,
            )
            Text(
                text = "登录后查看实时数据与股票管理",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
            )

            OutlinedTextField(
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("login.username")
                    .onGloballyPositioned {
                        usernameAutofillNode.boundingBox = it.boundsInWindow()
                    }
                    .onFocusChanged {
                        if (it.isFocused) {
                            autofill?.requestAutofillForNode(usernameAutofillNode)
                        } else {
                            autofill?.cancelAutofillForNode(usernameAutofillNode)
                        }
                    },
                value = username,
                onValueChange = { username = it },
                label = { Text("邮箱/用户名") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(
                    keyboardType = KeyboardType.Text,
                    imeAction = ImeAction.Next,
                ),
            )
            OutlinedTextField(
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("login.password")
                    .onGloballyPositioned {
                        passwordAutofillNode.boundingBox = it.boundsInWindow()
                    }
                    .onFocusChanged {
                        if (it.isFocused) {
                            autofill?.requestAutofillForNode(passwordAutofillNode)
                        } else {
                            autofill?.cancelAutofillForNode(passwordAutofillNode)
                        }
                    },
                value = password,
                onValueChange = { password = it },
                label = { Text("密码") },
                singleLine = true,
                visualTransformation = if (passwordVisible) {
                    VisualTransformation.None
                } else {
                    PasswordVisualTransformation()
                },
                keyboardOptions = KeyboardOptions(
                    keyboardType = KeyboardType.Password,
                    imeAction = ImeAction.Done,
                ),
                keyboardActions = KeyboardActions(
                    onDone = { submitLogin() },
                ),
                trailingIcon = {
                    IconButton(
                        modifier = Modifier.testTag("login.passwordToggle"),
                        onClick = { passwordVisible = !passwordVisible },
                    ) {
                        Icon(
                            imageVector = if (passwordVisible) {
                                Icons.Filled.VisibilityOff
                            } else {
                                Icons.Filled.Visibility
                            },
                            contentDescription = if (passwordVisible) "隐藏密码" else "显示密码",
                        )
                    }
                },
            )

            Button(
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("login.submit"),
                enabled = !authenticating,
                onClick = ::submitLogin,
            ) {
                if (authenticating) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(18.dp),
                        strokeWidth = 2.dp,
                        color = LocalContentColor.current,
                    )
                } else {
                    Text("登录")
                }
            }

            // 错误横幅放在按钮之后：出现/消失只影响卡片底部，不会把输入框和按钮顶开，
            // 避免自动化按坐标点击时错位。
            val displayError = localError ?: error
            if (!displayError.isNullOrBlank()) {
                NoticeBanner(
                    modifier = Modifier.testTag("login.error"),
                    text = displayError,
                    tone = BannerTone.Error,
                )
            }
        }
    }
}
