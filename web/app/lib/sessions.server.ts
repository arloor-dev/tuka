import { createCookieSessionStorage } from "react-router";
import bcrypt from "bcrypt";
import { executeQuerySingle } from "./db.server";

interface UserInfo {
  id: string;
  username: string;
  email: string;
}

type SessionData = {
  userId: string;
  username: string;
  email: string;
  id: string;
};

type SessionFlashData = {
  error: string;
};

const { getSession, commitSession, destroySession } =
  createCookieSessionStorage<SessionData, SessionFlashData>({
    // a Cookie from `createCookie` or the CookieOptions to create one
    cookie: {
      name: "__session",

      // all of these are optional
      // domain: "reactrouter.com",
      // Expires can also be set (although maxAge overrides it when used in combination).
      // Note that this method is NOT recommended as `new Date` creates only one date on each server deployment, not a dynamic date in the future!
      //
      // expires: new Date(Date.now() + 60_000),
      httpOnly: true,
      maxAge: 6048000, // -1 means the session will not expire
      path: "/",
      sameSite: "lax",
      secrets: [process.env.SESSION_SECRET || "fallback-secret", "s3cret1"],
      secure: false,
    },
  });

/**
 * 验证用户凭据
 * @param username 用户名
 * @param password 密码
 * @returns 成功时返回完整用户信息，失败时返回null
 */
export async function validateCredentials(
  username: FormDataEntryValue | null,
  password: FormDataEntryValue | null,
): Promise<UserInfo | null> {
  // 基本验证
  if (
    !username ||
    !password ||
    typeof username !== "string" ||
    typeof password !== "string"
  ) {
    return null;
  }

  try {
    // 从MySQL数据库中查询用户信息
    const user = await executeQuerySingle<{
      id: string;
      username: string;
      email: string;
      password_hash: string;
    }>(
      "SELECT id, username, email, password_hash FROM users WHERE email = ? and deleted = 0",
      [username],
    );

    // 如果用户不存在，返回null
    if (!user) {
      console.error("User not found:", username);
      return null;
    }

    // 使用bcrypt验证密码
    const isPasswordValid = await bcrypt.compare(password, user.password_hash);

    if (isPasswordValid) {
      return {
        id: user.id,
        username: user.username,
        email: user.email,
      }; // 身份验证成功时返回完整用户信息
    }
    console.error("Invalid password for user:", username);

    // 身份验证失败
    return null;
  } catch (error) {
    console.error("Authentication error:", error);
    return null;
  }
}

export { getSession, commitSession, destroySession };
