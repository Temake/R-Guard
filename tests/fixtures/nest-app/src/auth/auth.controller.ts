import { Body, Controller, HttpCode, Post } from '@nestjs/common';
import { ApiTags } from '@nestjs/swagger';
import { RegisterDto } from './dto/register.dto';
import { AuthTokensDto, ResendOtpDto, VerifyOtpDto } from './dto/verify-otp.dto';

@ApiTags('auth')
@Controller('auth')
export class AuthController {
  constructor(private readonly auth: AuthService) {}

  @Post('register')
  register(@Body() dto: RegisterDto): Promise<{ userId: string }> {
    return this.auth.register(dto);
  }

  @Post('otp/resend')
  @HttpCode(202)
  resend(@Body() dto: ResendOtpDto) {
    return this.auth.resend(dto.phoneNumber);
  }

  @Post('otp/verify')
  @HttpCode(200)
  async verify(@Body() dto: VerifyOtpDto): Promise<AuthTokensDto> {
    return this.auth.verify(dto);
  }
}
